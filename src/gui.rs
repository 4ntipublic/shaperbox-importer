//! Single-window native GUI. The plugin stays in a separate worker process so
//! the GUI is responsive and the plugin is created on the worker main thread.
use crate::app::Event;
use iced::{
    alignment, font, time, window, Background, Border, Color, Element, Font, Length, Size,
    Subscription, Task, Theme,
    widget::{button, checkbox, column, container, pick_list, progress_bar, row, scrollable, text, text_input, Space},
};
use std::{
    collections::VecDeque, fs::{self,File}, io::Read, path::PathBuf,
    os::windows::process::CommandExt, process::{Child,Command,ExitStatus,Stdio},
    time::Duration,
};

const BG: Color = Color::from_rgb(0.043,0.051,0.063);
const PANEL: Color = Color::from_rgb(0.075,0.087,0.105);
const EDGE: Color = Color::from_rgb(0.15,0.18,0.22);
const TEXT: Color = Color::from_rgb(0.91,0.94,0.96);
const MUTED: Color = Color::from_rgb(0.56,0.62,0.68);
const ACCENT: Color = Color::from_rgb(0.33,0.94,0.75);
const WARN: Color = Color::from_rgb(1.0,0.64,0.37);
const RED: Color = Color::from_rgb(1.0,0.36,0.43);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Mode { #[default] Import, DryRun, Probe }
impl Mode {
    const ALL: [Self;3]=[Self::Import,Self::DryRun,Self::Probe];
}
impl std::fmt::Display for Mode {
    fn fmt(&self,f:&mut std::fmt::Formatter<'_>)->std::fmt::Result {
        f.write_str(match self {Self::Import=>"Import presets",Self::DryRun=>"Dry run (preview only)",Self::Probe=>"Probe (test one preset)"})
    }
}

#[derive(Debug,Clone)]
struct Options {
    mode: Mode, limit: String, restart: String, backup: bool, force: bool,
    data: String, plugin: String, version: String,
}
impl Default for Options {
    fn default()->Self {
        Self {mode:Mode::Import,limit:String::new(),restart:"100".into(),backup:true,force:false,
            data:String::new(),plugin:String::new(),version:"75".into()}
    }
}
impl Options {
    fn apply(&self,cmd:&mut Command)->Result<(),String> {
        let restart=self.restart.trim().parse::<usize>().map_err(|_|"Restart interval must be a non-negative whole number.".to_string())?;
        let version=self.version.trim().parse::<i64>().map_err(|_|"Database version must be a positive whole number.".to_string())?;
        if version<=0 {return Err("Database version must be positive.".into());}
        cmd.arg("--restart-every").arg(restart.to_string()).arg("--db-version").arg(version.to_string());
        if !self.limit.trim().is_empty() {
            let n=self.limit.trim().parse::<u32>().map_err(|_|"Preset limit must be a positive whole number.".to_string())?;
            if n==0 {return Err("Preset limit must be greater than zero.".into());}
            cmd.arg("--limit").arg(n.to_string());
        }
        match self.mode {Mode::Import=>{},Mode::DryRun=>{cmd.arg("--dry-run");},Mode::Probe=>{cmd.arg("--probe");}}
        if !self.backup {cmd.arg("--no-backup");}
        if self.force {cmd.arg("--force");}
        if !self.data.trim().is_empty() {cmd.arg("--data-dir").arg(self.data.trim());}
        if !self.plugin.trim().is_empty() {cmd.arg("--plugin").arg(self.plugin.trim());}
        Ok(())
    }
}

struct Job {
    child: Child, _dir: tempfile::TempDir, cancel: PathBuf, events: File, pending: Vec<u8>,
}
impl Job {
    fn start(folder:&str,options:&Options)->Result<Self,String> {
        let mut cmd=Command::new(std::env::current_exe().map_err(|e|e.to_string())?);
        cmd.arg("--worker").arg(folder);
        options.apply(&mut cmd)?;
        let dir=tempfile::tempdir().map_err(|e|e.to_string())?;
        let path=dir.path().join("events.jsonl");
        File::create(&path).map_err(|e|e.to_string())?;
        let events=File::open(&path).map_err(|e|e.to_string())?;
        let cancel=dir.path().join("cancel");
        let child=cmd.env("SBX_EVENT_FILE",&path).env("SBX_CANCEL_FILE",&cancel)
            .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null())
            .creation_flags(0x08000000).spawn().map_err(|e|e.to_string())?;
        Ok(Self{child,_dir:dir,cancel,events,pending:Vec::new()})
    }
    fn request_cancel(&self)->Result<(),String> {fs::write(&self.cancel,b"cancel").map_err(|e|e.to_string())}
    fn poll(&mut self)->Result<(Vec<Event>,Option<ExitStatus>),String> {
        // Check termination first so the final read drains everything the
        // worker wrote. Keep incomplete lines for the next poll.
        let status=self.child.try_wait().map_err(|e|e.to_string())?;
        self.events.read_to_end(&mut self.pending).map_err(|e|e.to_string())?;
        let mut out=Vec::new();
        if let Some(end)=self.pending.iter().rposition(|b|*b==b'\n') {
            for line in self.pending[..=end].split(|b|*b==b'\n') {
                if !line.is_empty() {
                    match serde_json::from_slice(line) {
                        Ok(event)=>out.push(event),
                        Err(e)=>out.push(Event::Log(format!("Invalid worker event: {e}"))),
                    }
                }
            }
            self.pending.drain(..=end);
        }
        Ok((out,status))
    }
}

#[derive(Debug,Clone)]
enum Message {
    Folder(String), Browse, Start, Cancel, Tick, Settings, Apply, Reset,
    Mode(Mode), Limit(String), Restart(String), Backup(bool), Force(bool),
    Data(String), BrowseData, Plugin(String), BrowsePlugin, Version(String),
    Close(window::Id),
}
#[derive(Default)]
struct App {
    folder:String, options:Options, draft:Options, settings:bool,
    job:Option<Job>, cancelling:bool, close_after:Option<window::Id>,
    status:String, error:Option<String>, log:VecDeque<String>,
    found:usize, missing:usize, total:usize, done:usize, saved:usize,
    failed:usize, skipped:usize, eta:Option<f64>, seconds:Option<f64>, current:String,
    finished:bool,
}
impl App {
    fn push_log(&mut self,line:String) {
        if self.log.len()>=120 {self.log.pop_front();}
        self.log.push_back(line);
    }
    fn event(&mut self,event:Event) {
        match event {
            Event::Status(s)=>{self.status=s.clone();self.push_log(s);}
            Event::Scan{total,missing,selected}=>{
                self.found=total;self.missing=missing;self.total=selected;
                self.push_log(format!("Found {total} files / {missing} new / {selected} selected"));
            }
            Event::Current{index:_,count,name}=>{
                self.total=count;self.current=name;
                if !self.cancelling {self.status="Converting preset...".into();}
            }
            Event::Progress{index,count,saved,failed,skipped,seconds,eta,detail}=>{
                self.done=index;self.total=count;self.saved=saved;self.failed=failed;self.skipped=skipped;
                self.eta=Some(eta);self.seconds=Some(seconds);self.push_log(detail);
            }
            Event::Log(s)=>self.push_log(s),
            Event::Error(s)=>{self.push_log(format!("ERROR: {s}"));self.error=Some(s);}
        }
    }
    fn cancel(&mut self) {
        if let Some(job)=&self.job {
            match job.request_cancel() {
                Ok(())=>{self.cancelling=true;self.status="Stopping after the current operation...".into();}
                Err(e)=>self.error=Some(format!("Could not request cancellation: {e}")),
            }
        }
    }
    fn update(&mut self,msg:Message)->Task<Message> {
        match msg {
            Message::Folder(s)=>if self.job.is_none(){self.folder=s;self.error=None;},
            Message::Browse=>if self.job.is_none(){
                let mut dialog=rfd::FileDialog::new().set_title("Select preset folder");
                if std::path::Path::new(&self.folder).is_dir(){dialog=dialog.set_directory(&self.folder);}
                if let Some(p)=dialog.pick_folder(){self.folder=p.to_string_lossy().into_owned();self.error=None;}
            },
            Message::Start=>if self.job.is_none() {
                self.error=None;
                if !std::path::Path::new(self.folder.trim()).is_dir() {
                    self.error=Some("Select a valid preset folder first.".into());
                } else {
                    match Job::start(self.folder.trim(),&self.options) {
                        Ok(job)=>{
                            self.job=Some(job); self.cancelling=false; self.finished=false;
                            self.status="Starting importer...".into(); self.log.clear();
                            self.found=0;self.missing=0;self.total=0;self.done=0;self.saved=0;
                            self.failed=0;self.skipped=0;self.eta=None;self.seconds=None;self.current.clear();
                        }
                        Err(e)=>self.error=Some(e),
                    }
                }
            },
            Message::Cancel=>self.cancel(),
            Message::Tick=>{
                if let Some(job)=&mut self.job {
                    match job.poll() {
                        Ok((events,exit))=>{
                            for event in events {self.event(event);}
                            if let Some(exit)=exit {
                                self.job=None;self.cancelling=false;self.finished=true;
                                match exit.code() {
                                    Some(0)=>{
                                        if self.status.is_empty(){self.status="Complete".into();}
                                        if self.options.mode==Mode::Import {self.status=format!("Complete — {} presets imported",self.saved);}
                                        else {self.done=self.total;}
                                    }
                                    Some(130)=>self.status="Cancelled — saved presets are kept".into(),
                                    Some(2) if self.failed>0=>self.status=format!("Complete with {} failed presets",self.failed),
                                    _=>{
                                        self.status="Import stopped".into();
                                        if self.error.is_none(){self.error=Some(format!("Worker exited with {exit}. Check your plugin installation."));}
                                    }
                                }
                                if let Some(id)=self.close_after.take(){return window::close(id);}
                            }
                        }
                        Err(e)=>self.error=Some(format!("Worker status: {e}")),
                    }
                }
            }
            Message::Settings=>if self.job.is_none(){self.draft=self.options.clone();self.settings=true;self.error=None;},
            Message::Apply=>{self.options=self.draft.clone();self.settings=false;},
            Message::Reset=>self.draft=Options::default(),
            Message::Mode(v)=>self.draft.mode=v,
            Message::Limit(v)=>self.draft.limit=v,
            Message::Restart(v)=>self.draft.restart=v,
            Message::Backup(v)=>self.draft.backup=v,
            Message::Force(v)=>self.draft.force=v,
            Message::Data(v)=>self.draft.data=v,
            Message::BrowseData=>if let Some(p)=rfd::FileDialog::new().set_title("Select ShaperBox data folder").pick_folder(){self.draft.data=p.to_string_lossy().into_owned();},
            Message::Plugin(v)=>self.draft.plugin=v,
            Message::BrowsePlugin=>if let Some(p)=rfd::FileDialog::new().set_title("Select ShaperBox VST3").add_filter("VST3",&["vst3"]).pick_file(){self.draft.plugin=p.to_string_lossy().into_owned();},
            Message::Version(v)=>self.draft.version=v,
            Message::Close(id)=>{
                if self.job.is_some(){self.close_after=Some(id);self.cancel();}
                else{return window::close(id);}
            }
        }
        Task::none()
    }
    fn subscription(&self)->Subscription<Message> {
        let close=window::close_requests().map(Message::Close);
        if self.job.is_some(){Subscription::batch([close,time::every(Duration::from_millis(100)).map(|_|Message::Tick)])}
        else{close}
    }
    fn view(&self)->Element<'_,Message> {
        if self.settings{return self.settings_view();}
        let running=self.job.is_some();
        let gear=action("⚙  Settings",false).on_press_maybe((!running).then_some(Message::Settings));
        let header=row![logo(),column![text("SHAPERBOX").size(25).font(bold()).color(TEXT),text("P R E S E T   I M P O R T E R").size(11).color(ACCENT)].spacing(3),
            Space::with_width(Length::Fill),gear].spacing(13).align_y(alignment::Vertical::Center);
        let folder_input=text_input("Select a folder containing your presets...", &self.folder)
            .on_input_maybe((!running).then_some(Message::Folder)).padding(13).size(14).width(Length::Fill);
        let folder=panel(column![
            section("01","PRESET SOURCE"),
            text("Choose a folder. Subfolders are included automatically.").size(14).color(MUTED),
            row![folder_input,action("Browse…",false).on_press_maybe((!running).then_some(Message::Browse))].spacing(10).align_y(alignment::Vertical::Center),
            row![chip("FXP"),chip("FST"),chip("VSTPRESET"),Space::with_width(Length::Fill),
                text(if self.options.mode==Mode::Import {"RECURSIVE SCAN"}else{"PREVIEW MODE"}).size(11).color(MUTED)].spacing(8).align_y(alignment::Vertical::Center)
        ].spacing(12));
        let label=if self.cancelling{"Stopping safely…"}else if running{"Importing…"}else{match self.options.mode{Mode::Import=>if self.finished{"Import again"}else{"Import presets"},Mode::DryRun=>"Preview presets",Mode::Probe=>"Test conversion"}};
        let start=action(label,true).width(Length::Fill).on_press_maybe((!running && !self.folder.trim().is_empty()).then_some(Message::Start));
        let cancel=action("Stop",false).on_press_maybe((running && !self.cancelling).then_some(Message::Cancel));
        let fraction=if self.total==0{0.0}else{self.done as f32/self.total as f32};
        let status=if self.status.is_empty(){"Ready to import"}else{self.status.as_str()};
        let active_color=if self.error.is_some(){RED}else if self.cancelling{WARN}else{ACCENT};
        let eta=self.eta.map(format_time).unwrap_or_else(||"—".into());
        let speed=self.seconds.map(|n|format!("{n:.2}s")).unwrap_or_else(||"—".into());
        let progress=panel(column![
            row![section("02","IMPORT SESSION"),Space::with_width(Length::Fill),text(format!("{:.0}%",fraction*100.0)).size(23).font(bold()).color(active_color)].align_y(alignment::Vertical::Center),
            row![text("●").size(12).color(active_color),text(status).size(14).color(TEXT)].spacing(8).align_y(alignment::Vertical::Center),
            progress_bar(0.0..=1.0,fraction).height(9).style(|_|progress_bar::Style{background:Background::Color(EDGE),bar:Background::Color(ACCENT),border:Border{radius:5.0.into(),..Border::default()}}),
            row![text(format!("{} / {} processed",self.done,self.total)).size(12).color(MUTED),Space::with_width(Length::Fill),text(format!("ETA {eta}   ·   Last {speed}")).size(12).color(MUTED)].align_y(alignment::Vertical::Center),
            row![stat("IMPORTED",self.saved,ACCENT),stat("FAILED",self.failed,RED),stat("SKIPPED",self.skipped, MUTED),stat("DISCOVERED",self.found,TEXT)].spacing(8),
            row![start,cancel].spacing(9),
            text("Close your DAW before importing. Saved presets survive a normal stop.").size(12).color(MUTED)
        ].spacing(12));
        let mut logs=column![text("ACTIVITY").size(11).font(bold()).color(MUTED)].spacing(5);
        if !self.current.is_empty(){logs=logs.push(text(format!("Current: {}",self.current)).size(12).color(ACCENT));}
        if let Some(err)=&self.error{logs=logs.push(text(err).size(13).color(RED));}
        if self.log.is_empty(){logs=logs.push(text("No activity yet.").size(12).color(MUTED));}
        else {
            for entry in self.log.iter().rev().take(12){
                logs=logs.push(text(entry).size(12).color(if entry.starts_with("ERROR")||entry.starts_with("Failed"){RED}else{MUTED}));
            }
        }
        let activity=panel(scrollable(logs).height(Length::Fixed(94.0)));
        let footer=row![text("NATIVE RUST / VST3").size(10).color(MUTED),Space::with_width(Length::Fill),text("v0.2.0  •  UNOFFICIAL TOOL").size(10).color(MUTED)];
        shell(scrollable(column![header,folder,progress,activity,footer].spacing(13).padding(22).width(Length::Fill)))
    }
    fn settings_view(&self)->Element<'_,Message> {
        let s=&self.draft;
        let head=row![column![text("Settings").size(29).font(bold()).color(TEXT),text("Tune the importer. Defaults are recommended.").size(13).color(MUTED)].spacing(5),
            Space::with_width(Length::Fill),action("Reset defaults",false).on_press(Message::Reset)].align_y(alignment::Vertical::Center);
        let mode=panel(column![
            section("01","IMPORT BEHAVIOUR"),
            text("Operation mode").size(13).color(TEXT),
            pick_list(Mode::ALL,Some(s.mode),Message::Mode).padding(10).width(Length::Fill),
            row![
                column![text("Preset limit").size(13).color(TEXT),text_input("Unlimited",&s.limit).on_input(Message::Limit).padding(10),text("Empty = import all").size(11).color(MUTED)].spacing(6).width(Length::Fill),
                column![text("Restart interval").size(13).color(TEXT),text_input("100",&s.restart).on_input(Message::Restart).padding(10),text("0 disables plugin restarts").size(11).color(MUTED)].spacing(6).width(Length::Fill)
            ].spacing(12)
        ].spacing(10));
        let safety=panel(column![
            section("02","SAFETY"),
            checkbox("Create automatic library backup",s.backup).on_toggle(Message::Backup).size(18),
            checkbox("Allow import while a DAW is running (unsafe)",s.force).on_toggle(Message::Force).size(18),
            text("Keep backups enabled and close all audio applications.").size(12).color(WARN)
        ].spacing(12));
        let advanced=panel(column![
            section("03","ADVANCED PATHS"),
            text("ShaperBox data directory").size(13).color(TEXT),
            row![text_input("Automatic: %APPDATA%\\Cableguys\\ShaperBox3",&s.data).on_input(Message::Data).padding(10).width(Length::Fill),action("Browse…",false).on_press(Message::BrowseData)].spacing(8),
            text("VST3 plugin location").size(13).color(TEXT),
            row![text_input("Automatic: standard VST3 folder",&s.plugin).on_input(Message::Plugin).padding(10).width(Length::Fill),action("Browse…",false).on_press(Message::BrowsePlugin)].spacing(8),
            text("Database schema version").size(13).color(TEXT),
            text_input("75",&s.version).on_input(Message::Version).padding(10).width(Length::Fixed(140.0)),
            text("Change only if verified against your installed ShaperBox version.").size(11).color(MUTED)
        ].spacing(9));
        let footer=row![text("Settings apply to the next import.").size(12).color(MUTED),Space::with_width(Length::Fill),action("Apply & close",true).width(Length::Fixed(160.0)).on_press(Message::Apply)].align_y(alignment::Vertical::Center);
        shell(column![container(head).padding(iced::Padding { bottom: 12.0, ..iced::Padding::default() }),scrollable(column![mode,safety,advanced].spacing(12)).height(Length::Fill),footer].spacing(12).padding(22).height(Length::Fill))
    }
}

fn format_time(n:f64)->String {
    let n=n.max(0.0) as u64;
    if n>=3600{format!("{}h {:02}m",n/3600,(n%3600)/60)}else if n>=60{format!("{}m {:02}s",n/60,n%60)}else{format!("{n}s")}
}
fn bold()->Font {Font{weight:font::Weight::Bold,..Font::DEFAULT}}
fn surface(color:Color,radius:f32)->container::Style {
    container::Style{background:Some(Background::Color(color)),border:Border{color:EDGE,width:1.0,radius:radius.into()},..Default::default()}
}
fn shell<'a>(content:impl Into<Element<'a,Message>>)->Element<'a,Message> {
    container(content).width(Length::Fill).height(Length::Fill).style(|_|container::Style{background:Some(Background::Color(BG)),..Default::default()}).into()
}
fn panel<'a>(content:impl Into<Element<'a,Message>>)->iced::widget::Container<'a,Message> {
    container(content).padding(15).width(Length::Fill).style(|_|surface(PANEL,10.0))
}
fn action<'a>(label:&'a str,primary:bool)->iced::widget::Button<'a,Message> {
    let label=text(label).size(14).font(bold()).align_x(alignment::Horizontal::Center);
    let label=if primary{label.width(Length::Fill)}else{label.width(Length::Shrink)};
    button(label)
        .padding([11,18]).style(move |_,status|{
            let disabled=status==button::Status::Disabled;
            let hovered=status==button::Status::Hovered;
            let bg=if disabled {EDGE}else if primary {if hovered{Color::from_rgb(0.52,1.0,0.83)}else{ACCENT}}else if hovered {Color::from_rgb(0.20,0.25,0.29)}else{PANEL};
            button::Style{background:Some(Background::Color(bg)),text_color:if disabled{MUTED}else if primary{BG}else{TEXT},
                border:Border{width:1.0,color:if primary&&!disabled{bg}else{EDGE},radius:7.0.into()},..Default::default()}
        })
}
fn section<'a>(index:&'a str,label:&'a str)->Element<'a,Message> {
    row![text(index).size(11).font(bold()).color(ACCENT),text(label).size(12).font(bold()).color(TEXT)].spacing(8).align_y(alignment::Vertical::Center).into()
}
fn chip<'a>(name:&'a str)->Element<'a,Message> {
    container(text(name).size(10).font(bold()).color(MUTED)).padding([5,8]).style(|_|surface(BG,4.0)).into()
}
fn stat<'a>(label:&'a str,value:usize,color:Color)->Element<'a,Message> {
    container(column![text(label).size(10).color(MUTED),text(value.to_string()).size(23).font(bold()).color(color)].spacing(5))
        .padding(10).width(Length::Fill).style(|_|surface(BG,6.0)).into()
}
fn logo()->Element<'static,Message> {
    let mut bars=row![].spacing(3).align_y(alignment::Vertical::Center);
    for height in [10.0,21.0,32.0,22.0,13.0] {
        bars=bars.push(container(Space::new(Length::Fixed(4.0),Length::Fixed(height)))
            .style(|_|container::Style{background:Some(Background::Color(ACCENT)),border:Border{radius:2.0.into(),..Border::default()},..Default::default()}));
    }
    container(bars).padding(10).style(|_|surface(PANEL,9.0)).into()
}
pub fn run()->iced::Result {
    iced::application("ShaperBox Importer",App::update,App::view)
        .theme(|_|Theme::custom("Studio".into(),iced::theme::Palette{background:BG,text:TEXT,primary:ACCENT,success:ACCENT,danger:RED}))
        .subscription(App::subscription)
        .window(window::Settings{size:Size::new(850.0,720.0),min_size:Some(Size::new(720.0,580.0)),exit_on_close_request:false,..Default::default()})
        .centered()
        .run()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn default_options_are_safe() {
        let s=Options::default();assert!(s.backup);assert!(!s.force);assert_eq!(s.mode,Mode::Import);
        let mut cmd=Command::new("dummy");assert!(s.apply(&mut cmd).is_ok());
        let args:Vec<_>=cmd.get_args().collect();assert!(!args.iter().any(|a|*a=="--no-backup"));
    }
    #[test] fn invalid_limit_rejected() {let mut s=Options::default();s.limit="0".into();assert!(s.apply(&mut Command::new("dummy")).is_err());}
}
