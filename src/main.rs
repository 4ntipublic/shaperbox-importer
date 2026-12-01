mod preset;
mod store;

#[cfg(windows)]
mod app;

fn main() {
    #[cfg(windows)]
    match app::run() {
        Ok(code) => std::process::exit(code),
        Err(e) => { eprintln!("ERROR: {e:#}"); std::process::exit(1); }
    }
    #[cfg(not(windows))]
    { eprintln!("Windows-only application; portable unit tests: cargo test"); std::process::exit(1); }
}
