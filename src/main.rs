#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

fn main() {
    #[cfg(windows)]
    {
        if std::env::args_os().nth(1).as_deref()==Some(std::ffi::OsStr::new("--worker")) {
            std::process::exit(shaperbox_importer_rust::app::worker());
        }
        if let Err(error)=shaperbox_importer_rust::gui::run() {
            rfd::MessageDialog::new().set_title("ShaperBox Importer")
                .set_description(format!("Could not open the interface: {error}")).show();
            std::process::exit(1);
        }
    }
    #[cfg(not(windows))]
    {eprintln!("Windows-only application.");std::process::exit(1);}
}
