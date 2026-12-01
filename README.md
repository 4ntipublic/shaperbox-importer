# ShaperBox Importer — native Windows GUI + CLI

Based on [MatthisBD/shaperbox-importer-windows](https://github.com/MatthisBD/shaperbox-importer-windows), originally [PhillipAmend/shaperbox-importer](https://github.com/PhillipAmend/shaperbox-importer). Unofficial; not affiliated with Cableguys. Requires an installed and licensed ShaperBox 3. No Python or Pedalboard. The plugin is hosted by [rust-vst3-host](https://github.com/HelgeSverre/rust-vst3-host); this version uses its Git main revision until compilation and integration testing can establish a pinned compatible revision. Cargo will record the exact revision in Cargo.lock on first build; commit that file.

**Status:** the original CLI compiled successfully on Windows; the GUI and worker IPC are new and require Windows CI and an actual ShaperBox test. The Windows host is experimental. Do not use on your only copy of a production library. Close all DAWs and other importers before use. The current database version 75 and queue format are inherited from upstream; verify they match your installed ShaperBox version.

## Quick start (GUI)

1. Download the Windows build from [Actions](https://github.com/4ntipublic/shaperbox-importer/actions) after a successful run.
2. Extract the ZIP and double-click `shaperbox-importer-rust.exe`.
3. Close your DAW, select your preset folder, and press **Import presets**. Subfolders are included.
4. Open the gear menu to set the operation mode (import, dry run, probe), preset limit, plugin restart interval, backup, DAW override, database path, VST3 path, and schema version.
5. Use **Stop** to cancel at the next safe boundary. Previously committed presets remain; start again to resume.

No terminal or Python is required. Iced renders the interface using its software renderer. Importing runs in a separate native worker process using the same engine as the CLI; a hung VST3 call can still delay stopping. Settings are session-only.

## Build and CLI (CMD)
Install Rust with `winget install Rustlang.Rustup` and Visual Studio Build Tools with Desktop development with C++. Reopen CMD. In this project folder:

```cmd
cargo test
cargo build --release --bins
```

If Cargo succeeds, the GUI is `target\release\shaperbox-importer-rust.exe` and the CLI is `target\release\shaperbox-importer-cli.exe`. To scan, probe conversion, and test with a small batch:

```cmd
target\release\shaperbox-importer-cli.exe "C:\path\to\presets" --dry-run
target\release\shaperbox-importer-cli.exe "C:\path\to\presets" --probe
target\release\shaperbox-importer-cli.exe "C:\path\to\presets" --limit 10
```

Check the ten presets in ShaperBox's MY PRESETS and verify their settings/sound, then close the DAW before a full run. The probe doesn't write importer DB/CAS entries; the third-party plugin may still perform its own writes. No guarantee of plugin compatibility or speedup until measured.

## Improvements over upstream
- One SQLite transaction per successful preset: prior commits survive a normal Ctrl+C. Ctrl+C requests a stop at the next preset boundary (a blocked plugin call can still delay cancellation). A forced kill can leave an orphan `.dat`, which a later import can reuse if its contents match.
- Restart VST3 instance every 100 attempts (configurable, `--restart-every 0` disables). Not guaranteed to release global plugin allocations or speed up conversion.
- Resume via existing preset names, matching upstream deduplication behavior. Identical names with different content are skipped; `.vstpreset` is preferred when duplicate formats are found. Failed files will be retried on the next invocation unless another file with that name has already been imported.
- Validates VST3 chunk table and compressed state. Bounded input/decompressed size. Raw FXP/FST extraction follows original marker method.
- Automatic backup before import, an advisory lock shared by this Rust importer, stop on DB errors, and progress/ETA.
- Tests for wrapper, malformed input, deduplication and rollback; Windows CI recipe. Tests are synthetic, not proof of ShaperBox compatibility.

## Recovery
Close all DAWs and importers. Find `%APPDATA%\Cableguys\ShaperBox3.backup-*`. Rename the active `ShaperBox3` to a different name and rename the chosen backup to `ShaperBox3`. Keep the renamed copy until you verify recovery. Backup folders have a unique suffix rather than a timestamp; inspect creation dates to identify the right one. A successful restore discards changes since the backup. Do not use `--no-backup` for initial testing.
