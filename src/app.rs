use crate::{preset,store};
use anyhow::{ensure, Context, Result};
use clap::Parser;
use rusqlite::{Connection,OpenFlags};
use std::{collections::HashSet, fs::{self,OpenOptions}, io::Write, path::{Path,PathBuf}, process::Command, sync::{Arc,atomic::{AtomicBool,Ordering}}, time::{Duration,Instant}};
use walkdir::WalkDir;
use vst3_host::{simple,Plugin};
use std::os::windows::process::CommandExt;
use serde::{Serialize,Deserialize};

#[derive(Parser)]
#[command(version, about="Bulk ShaperBox 3 preset importer (experimental Rust port)")]
struct Args {
    /// Directory containing .fst, .fxp or .vstpreset files
    folder: PathBuf,
    /// List unique missing presets without loading the plugin or changing the database
    #[arg(long, conflicts_with="probe")] dry_run: bool,
    /// Convert one preset, but do not write to the importer database/CAS
    #[arg(long)] probe: bool,
    /// Maximum presets to attempt this run
    #[arg(long, value_parser=clap::value_parser!(u32).range(1..))] limit: Option<u32>,
    /// Recreate the VST3 instance after this many attempts; 0 disables
    #[arg(long, default_value_t=100)] restart_every: usize,
    #[arg(long)] no_backup: bool,
    #[arg(long)] force: bool,
    #[arg(long)] data_dir: Option<PathBuf>,
    #[arg(long)] plugin: Option<PathBuf>,
    /// Database version confirmed from a manually saved preset (upstream uses 75)
    #[arg(long,default_value_t=75)] db_version: i64,
}
fn ext(p: &Path) -> String { p.extension().and_then(|s|s.to_str()).unwrap_or("").to_ascii_lowercase() }
fn name(p: &Path) -> Result<&str> { p.file_stem().and_then(|s|s.to_str()).context("non-Unicode preset name") }
fn check_daw() -> Result<()> {
    let p=Command::new("tasklist").args(["/fo","csv","/nh"]).creation_flags(0x08000000).output().context("running tasklist")?;
    ensure!(p.status.success(),"tasklist failed");
    let output=String::from_utf8_lossy(&p.stdout);
    let hits: Vec<_>=output.lines().filter_map(|l|l.split(',').next()).filter(|l| {
        let x=l.to_ascii_lowercase();
        ["ableton","fl64","fl studio","bitwig","reaper","cubase","studio one","nuendo","protools","cakewalk","reason"].iter().any(|s|x.contains(*s))
    }).collect();
    ensure!(hits.is_empty(),"close your DAW first: {}",hits.join(", "));
    Ok(())
}
fn load(path: &Path) -> Result<Plugin> {
    simple::load_plugin(path).map_err(|e|anyhow::anyhow!("VST3 load failed: {e}"))
}
fn migrate(plugin: &mut Plugin, src: &Path, temp: &Path) -> Result<Vec<u8>> {
    const MAX_FILE: u64=64*1024*1024;
    ensure!(fs::metadata(src)?.len()<=MAX_FILE,"preset too large");
    let bytes=fs::read(src)?;
    let input=temp.join("input.vstpreset");
    let output=temp.join("output.vstpreset");
    let load_path=if ext(src)=="vstpreset" {
        // Verify class and state before allowing the plugin to consume it.
        preset::component(&bytes)?; src
    } else {
        fs::write(&input,preset::wrap(preset::zip_chunk(&bytes)?))?;
        input.as_path()
    };
    plugin.load_vstpreset(load_path).map_err(|e|anyhow::anyhow!("load preset: {e}"))?;
    if output.exists() { fs::remove_file(&output)?; }
    plugin.save_vstpreset(&output).map_err(|e|anyhow::anyhow!("save preset: {e}"))?;
    Ok(preset::component(&fs::read(output)?)?.to_vec())
}
fn paths(folder: &Path) -> Result<Vec<PathBuf>> {
    ensure!(folder.is_dir(),"preset folder does not exist");
    let mut out=Vec::new();
    for e in WalkDir::new(folder).follow_links(false) {
        let e=e?;
        if e.file_type().is_file() && matches!(ext(e.path()).as_str(),"fxp"|"fst"|"vstpreset") { out.push(e.into_path()); }
    }
    // Prefer standard VST3 files when multiple formats have the same name.
    out.sort_by(|a,b| (ext(a)!="vstpreset",a).cmp(&(ext(b)!="vstpreset",b)));
    Ok(out)
}
fn read_known(db: &Path) -> Result<HashSet<String>> {
    let c=Connection::open_with_flags(db,OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let mut stmt=c.prepare("SELECT name FROM presets")?;
    let rows=stmt.query_map([],|r|r.get(0))?;
    Ok(rows.collect::<rusqlite::Result<HashSet<String>>>()?)
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Event {
    Status(String),
    Scan { total: usize, missing: usize, selected: usize },
    Current { index: usize, count: usize, name: String },
    Progress { index: usize, count: usize, saved: usize, failed: usize, skipped: usize, seconds: f64, eta: f64, detail: String },
    Log(String),
    Error(String),
}

pub fn run() -> Result<i32> {
    let args=Args::parse();
    let cancel=Arc::new(AtomicBool::new(false));
    let flag=cancel.clone();
    ctrlc::set_handler(move || { flag.store(true,Ordering::SeqCst); })?;
    run_with(args, || cancel.load(Ordering::SeqCst), |event| {
        match event {
            Event::Status(s)|Event::Log(s) => println!("{s}"),
            Event::Error(s) => eprintln!("{s}"),
            Event::Scan {total,missing,selected} => println!("Found {total}; already present/duplicate: {}; missing: {missing}; selected: {selected}",total-missing),
            Event::Current {index,count,name} => println!("[{index}/{count}] converting {name} ..."),
            Event::Progress {index,count,saved,failed,skipped,seconds,eta,detail} => println!("[{index}/{count}] {detail} ({seconds:.2}s; ETA {eta:.0}s) | saved {saved}, failed {failed}, skipped {skipped}"),
        }
    })
}

// A second invocation of the GUI executable runs the original VST3 host on
// its own main thread. IPC uses a private event file and cancellation marker.
pub fn worker() -> i32 {
    let result=(|| -> Result<i32> {
        let event_path=PathBuf::from(std::env::var_os("SBX_EVENT_FILE").context("missing event file")?);
        let cancel_path=PathBuf::from(std::env::var_os("SBX_CANCEL_FILE").context("missing cancel file")?);
        let mut file=OpenOptions::new().create(true).append(true).open(event_path)?;
        let mut report=|event: Event| {
            if let Ok(line)=serde_json::to_string(&event) {
                let _=writeln!(file,"{line}");
            }
        };
        let args=Args::try_parse_from(std::iter::once(std::ffi::OsString::from("shaperbox-importer")).chain(std::env::args_os().skip(2)));
        let run=args.map_err(anyhow::Error::from).and_then(|args|run_with(args,||cancel_path.exists(),&mut report));
        match run {
            Ok(code)=>Ok(code),
            Err(e)=>{report(Event::Error(format!("{e:#}")));Ok(1)}
        }
    })();
    result.unwrap_or(1)
}

fn run_with(args: Args, cancelled: impl Fn() -> bool, mut report: impl FnMut(Event)) -> Result<i32> {
    report(Event::Status("Checking library and scanning folders...".into()));
    if cancelled() { return Ok(130); }
    let root=match args.data_dir.clone() { Some(p)=>p,None=>PathBuf::from(std::env::var_os("APPDATA").context("APPDATA missing")?).join("Cableguys").join("ShaperBox3") };
    let plugin_path=args.plugin.clone().unwrap_or_else(||PathBuf::from(r"C:\Program Files\Common Files\VST3\ShaperBox 3.vst3"));
    let db=root.join("presets.db");
    ensure!(db.is_file(),"database not found: {}",db.display());
    ensure!(args.db_version>0,"invalid DB version");
    let all=paths(&args.folder.canonicalize()?)?;
    let total=all.len();
    let mut known=read_known(&db)?;
    let mut todo=Vec::new();
    for p in all { if known.insert(name(&p)?.to_owned()) { todo.push(p); } }
    let missing=todo.len();
    if let Some(n)=args.limit { todo.truncate(n as usize); }
    if args.probe { todo.truncate(1); }
    report(Event::Scan {total,missing,selected:todo.len()});
    if cancelled() { return Ok(130); }
    if args.dry_run {
        for p in todo {
            if cancelled() { return Ok(130); }
            report(Event::Log(format!("Would import: {} ({})",name(&p)?,ext(&p))));
        }
        report(Event::Status("Dry run complete. No presets were written.".into()));
        return Ok(0);
    }
    if todo.is_empty() { report(Event::Status("No new presets to import.".into())); return Ok(0); }
    ensure!(plugin_path.exists(),"plugin not found: {}",plugin_path.display());
    if !args.force { check_daw()?; }
    // Cooperating Rust importers use an OS-held exclusive lock, released on exit.
    // This does NOT lock DAWs or the older Python importer: close them yourself.
    let _lock=OpenOptions::new().create(true).read(true).write(true).truncate(false).open(root.parent().context("no data parent")?.join("ShaperBox3.rust-import.lock"))?;
    fs2::FileExt::try_lock_exclusive(&_lock).context("another Rust importer is running")?;
    if !args.no_backup && !args.probe {
        report(Event::Status("Creating library backup...".into()));
        report(Event::Log(format!("Backup: {}",store::backup(&root)?.display())));
    }
    if cancelled() { return Ok(130); }
    report(Event::Status("Loading ShaperBox 3...".into()));
    let temp=tempfile::tempdir()?;
    let mut plugin=Some(load(&plugin_path)?);
    if args.probe {
        let src=&todo[0];
        let chunk=migrate(plugin.as_mut().unwrap(),src,temp.path())?;
        report(Event::Status(format!("PROBE OK: {} ({} bytes); no importer DB/CAS writes",name(src)?,chunk.len())));
        return Ok(0);
    }
    let mut conn=Connection::open_with_flags(&db,OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    conn.busy_timeout(Duration::from_secs(5))?;
    let mut ok=0usize; let mut failed=0usize; let mut skipped=0usize;
    let start=Instant::now();
    let count=todo.len();
    for (i,src) in todo.iter().enumerate() {
        if cancelled() { break; }
        if !args.force && i%50==0 { check_daw()?; }
        if plugin.is_none() || (args.restart_every!=0 && i!=0 && i%args.restart_every==0) {
            report(Event::Status("Refreshing plugin instance...".into()));
            drop(plugin.take());
            plugin=Some(load(&plugin_path)?);
        }
        let n=name(src)?;
        report(Event::Current {index:i+1,count,name:n.to_owned()});
        let t=Instant::now();
        let detail;
        match migrate(plugin.as_mut().unwrap(),src,temp.path()) {
            Ok(chunk)=>{
                // Cancellation finishes the in-flight preset (then exits at the next boundary).
                match store::insert(&mut conn,&root,&chunk,n,args.db_version) {
                    Ok(true)=>{ok+=1; detail=format!("Saved {n}");}
                    Ok(false)=>{skipped+=1; detail=format!("Skipped {n}");}
                    Err(e)=>{return Err(e.context("Database/file error; stopping"));}
                }
            }
            Err(e)=>{failed+=1; detail=format!("Failed {n}: {e:#}"); drop(plugin.take());}
        }
        let eta=start.elapsed().as_secs_f64()/(i+1) as f64*(count-i-1) as f64;
        report(Event::Progress {index:i+1,count,saved:ok,failed,skipped,seconds:t.elapsed().as_secs_f64(),eta,detail});
    }
    report(Event::Status(format!("Committed: {ok}, failed: {failed}, skipped: {skipped}.")));
    if cancelled() { report(Event::Status("Cancelled safely at preset boundary. Run again to resume.".into())); return Ok(130); }
    Ok(if failed>0 { 2 } else { 0 })
}
