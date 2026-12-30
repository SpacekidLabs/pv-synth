//! Where presets are kept, the same folder for every host, and how a file is saved.

use std::path::{Path, PathBuf};
use std::{fs, io};

/// An absolute path from the environment.
pub fn env_path(name: &str) -> Option<PathBuf> {
    std::env::var_os(name).map(PathBuf::from).filter(|p| p.is_absolute())
}

/// `sub` in the home folder: the folder to save in first, then the ones that are only read.
///
/// A sandboxed Mac host (GarageBand) sets HOME to its container, `~/Library/Containers/<app>/Data`,
/// and presets saved there don't show up in any other host. So the real home comes first whenever
/// the sandbox lets the plugin save there.
pub fn mac(home: &Path, sub: &str) -> Vec<PathBuf> {
    let in_container = home.ends_with("Data") && home.ancestors().nth(2).is_some_and(|c| c.ends_with("Library/Containers"));
    let real = home.ancestors().nth(4).filter(|_| in_container);
    shared_first(real.map(|h| h.join(sub)), home.join(sub))
}

/// `sub` in the data folder, as in [`mac`]. Inside a Flatpak, XDG_DATA_HOME is the app's own
/// `~/.var/app/<id>/data`; the host's folder comes first whenever the sandbox lets the plugin save there.
pub fn linux(sub: &str) -> Vec<PathBuf> {
    let flatpak = std::env::var_os("FLATPAK_ID").is_some();
    linux_from(flatpak, env_path("HOST_XDG_DATA_HOME"), env_path("XDG_DATA_HOME"), env_path("HOME"), sub)
}

fn linux_from(flatpak: bool, host: Option<PathBuf>, xdg: Option<PathBuf>, home: Option<PathBuf>, sub: &str) -> Vec<PathBuf> {
    let home = home.map(|h| h.join(".local/share"));
    let shared = host.or_else(|| home.clone()).filter(|d| flatpak && d.is_dir());
    match xdg.or(home) {
        Some(own) => shared_first(shared.map(|d| d.join(sub)), own.join(sub)),
        None => Vec::new(),
    }
}

fn shared_first(shared: Option<PathBuf>, own: PathBuf) -> Vec<PathBuf> {
    match shared {
        Some(shared) if shared == own => vec![own],
        Some(shared) if can_save(&shared) => vec![shared, own],
        Some(shared) => vec![own, shared],
        None => vec![own],
    }
}

/// Tries it: what a sandbox allows can't be read from the folder.
fn can_save(dir: &Path) -> bool {
    let probe = dir.join(format!(".spacekidlabs-{}", std::process::id()));
    let ok = fs::create_dir_all(dir).and_then(|_| fs::write(&probe, "")).is_ok();
    let _ = fs::remove_file(&probe);
    ok
}

/// Windows can't make a file whose name up to the first dot is CON, PRN, AUX, NUL, COM1–COM9
/// or LPT1–LPT9, whatever follows.
pub fn windows_reserved(stem: &str) -> bool {
    let first = stem.split('.').next().unwrap_or_default().trim_end().to_ascii_uppercase();
    let numbered = first.len() == 4 && (first.starts_with("COM") || first.starts_with("LPT")) && matches!(first.as_bytes()[3], b'1'..=b'9');
    numbered || matches!(first.as_str(), "CON" | "PRN" | "AUX" | "NUL")
}

/// Written beside the target first, so a failed save leaves the old file whole.
pub fn write_whole(path: &Path, text: &str) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let partial = path.with_extension("partial");
    fs::write(&partial, text).and_then(|_| fs::rename(&partial, path)).inspect_err(|_| {
        let _ = fs::remove_file(&partial);
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("skl-folders-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_sandboxed_mac_host_saves_in_the_real_home() {
        let real = temp("mac");
        let container = real.join("Library/Containers/com.example.host/Data");
        fs::create_dir_all(&container).unwrap();
        assert_eq!(mac(&container, "Presets/X"), [real.join("Presets/X"), container.join("Presets/X")]);
        assert_eq!(fs::read_dir(real.join("Presets/X")).unwrap().count(), 0, "nothing left behind");
        assert_eq!(mac(&real, "Presets/X"), [real.join("Presets/X")]);
        // The sandbox says no: a file is in the way here.
        fs::write(real.join("Closed"), "").unwrap();
        assert_eq!(mac(&container, "Closed/X"), [container.join("Closed/X"), real.join("Closed/X")]);
        fs::remove_dir_all(&real).unwrap();
    }

    #[test]
    fn a_flatpak_host_saves_in_the_hosts_folder() {
        let home = temp("flatpak");
        let (data, own) = (home.join(".local/share"), home.join(".var/app/x/data"));
        let find = |flatpak| linux_from(flatpak, None, Some(own.clone()), Some(home.clone()), "X");
        assert_eq!(find(true), [own.join("X")], "the sandbox hides the host's folder");
        fs::create_dir_all(&data).unwrap();
        assert_eq!(find(true), [data.join("X"), own.join("X")]);
        assert_eq!(find(false), [own.join("X")], "XDG_DATA_HOME counts outside a Flatpak");
        assert_eq!(linux_from(false, None, None, Some(home.clone()), "X"), [data.join("X")]);
        assert!(linux_from(false, None, None, None, "X").is_empty());
        fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn names_windows_keeps_for_itself() {
        for name in ["CON", "con", "Nul", "aux.old", "PRN .x", "COM1", "lpt9"] {
            assert!(windows_reserved(name), "{name}");
        }
        for name in ["Console", "COM", "COM10", "Null", "_CON", "Rain", ""] {
            assert!(!windows_reserved(name), "{name}");
        }
    }

    #[test]
    fn a_failed_save_keeps_the_old_file() {
        let dir = temp("save");
        let file = dir.join("a.x");
        write_whole(&file, "one").unwrap();
        write_whole(&file, "two").unwrap();
        // The new file can't be written: a folder is in its place.
        fs::create_dir(dir.join("a.partial")).unwrap();
        assert!(write_whole(&file, "three").is_err());
        assert_eq!(fs::read_to_string(&file).unwrap(), "two");
        fs::remove_dir_all(&dir).unwrap();
    }
}
