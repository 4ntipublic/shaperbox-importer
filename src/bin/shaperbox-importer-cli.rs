fn main() {
    #[cfg(windows)]
    match shaperbox_importer_rust::app::run() {
        Ok(code)=>std::process::exit(code),
        Err(e)=>{eprintln!("ERROR: {e:#}");std::process::exit(1);}
    }
    #[cfg(not(windows))]
    {eprintln!("Windows-only application.");std::process::exit(1);}
}
