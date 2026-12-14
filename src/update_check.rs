//! "Update available" banner (SpaceKidLabs website#110).
//!
//! The same file lives in BIRD, GENDY and PV Synth; change it in all three.
//!
//! When the editor first draws, a background thread asks
//! `https://spacekidlabs.com/api/update/<slug>?v=<installed>&os=<macos|windows|linux>`
//! for the latest version for this OS, at most once a day (the answer is kept in
//! `updates.json` in the plugin's settings folder, with the OS it was for). If it
//! is newer than this build, a small banner at the bottom of the window links to
//! where the site says to get it: the GitHub release page on macOS, the
//! windows-test / linux-test archive on Windows and Linux (website#239). When the
//! site has no build for this OS, or can't be reached, nothing is shown. Nothing
//! runs on the audio thread.
//!
//! The request goes through the system's `curl` (built into macOS and
//! Windows 10+), so the plugin carries no HTTP or TLS code of its own.
//!
//! To see the banner while testing, start the host with
//! `SPACEKIDLABS_UPDATE_TEST=1`: the installed version then counts as 0.0.0
//! and the once-a-day limit and "Not now" are ignored. `SPACEKIDLABS_UPDATE_OFF=1`
//! turns the check off (the showcase recorder sets it, so no banner is filmed).

use nih_plug_egui::egui::{self, Align2, Color32, Context, CornerRadius, Frame, RichText, Stroke};
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

const API: &str = "https://spacekidlabs.com/api/update/";
const DAY: u64 = 24 * 60 * 60;

/// Sent as `os=`, so the site answers with the build for this OS.
const OS: &str = if cfg!(target_os = "macos") {
    "macos"
} else if cfg!(windows) {
    "windows"
} else {
    "linux"
};

/// Banner colours, so each plugin can match its own look.
#[derive(Clone, Copy)]
pub struct BannerStyle {
    pub fill: Color32,
    pub ink: Color32,
    pub accent: Color32,
    pub line: Color32,
}

#[derive(Clone)]
struct Found {
    latest: String,
    url: String,
}

pub struct UpdateCheck {
    slug: &'static str,
    name: &'static str,
    current: &'static str,
    found: Arc<Mutex<Option<Found>>>,
    started: bool,
    hidden: bool,
}

impl UpdateCheck {
    /// `slug` as on spacekidlabs.com/tools, `name` as shown to the user (also
    /// the settings folder), `current` is normally `env!("CARGO_PKG_VERSION")`.
    pub fn new(slug: &'static str, name: &'static str, current: &'static str) -> Self {
        Self {
            slug,
            name,
            current,
            found: Arc::new(Mutex::new(None)),
            started: false,
            hidden: false,
        }
    }

    /// Call every frame. Starts the check on the first call and draws the
    /// banner once a newer version is known.
    pub fn show(&mut self, ctx: &Context, style: BannerStyle) {
        if !self.started {
            self.started = true;
            self.start(ctx.clone());
        }
        if self.hidden {
            return;
        }
        let Some(found) = self.found.lock().ok().and_then(|f| f.clone()) else {
            return;
        };
        egui::Area::new(egui::Id::new(("spacekidlabs-update", self.slug)))
            .anchor(Align2::CENTER_BOTTOM, [0., -12.])
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                Frame::NONE
                    .fill(style.fill)
                    .stroke(Stroke::new(1., style.line))
                    .corner_radius(CornerRadius::same(6))
                    .inner_margin(egui::Margin::symmetric(14, 8))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 14.;
                            ui.label(
                                RichText::new(format!("{} {} is out", self.name, found.latest))
                                    .color(style.ink)
                                    .size(14.),
                            );
                            let get = ui.add(
                                egui::Button::new(
                                    RichText::new("Get the update").color(style.fill).size(14.).strong(),
                                )
                                .fill(style.accent)
                                .corner_radius(CornerRadius::same(4)),
                            );
                            if get.on_hover_text(&found.url).clicked() {
                                open_url(&found.url);
                            }
                            let quiet = |text: &str| {
                                egui::Button::new(RichText::new(text).color(style.ink).size(13.)).frame(false)
                            };
                            if ui.add(quiet("Not now")).on_hover_text("Hide until the next version").clicked() {
                                self.hidden = true;
                                self.save(|s| s.skipped = Some(found.latest.clone()));
                            }
                            if ui
                                .add(quiet("Stop checking"))
                                .on_hover_text("Don't look for updates again")
                                .clicked()
                            {
                                self.hidden = true;
                                self.save(|s| s.off = true);
                            }
                        });
                    });
            });
    }

    fn start(&self, ctx: Context) {
        let (slug, current, found, file) = (self.slug, self.current, self.found.clone(), settings_file(self.name));
        if std::env::var_os("SPACEKIDLABS_UPDATE_OFF").is_some() {
            return;
        }
        let testing = std::env::var_os("SPACEKIDLABS_UPDATE_TEST").is_some();
        let current = if testing { "0.0.0" } else { current };
        let spawned = std::thread::Builder::new()
            .name("update check".into())
            .spawn(move || {
                let mut s = Settings::load(file.as_ref());
                if s.off && !testing {
                    return;
                }
                // An answer cached for another OS (or by a version that didn't say) may be a
                // Mac release: ask again.
                if s.os.as_deref() != Some(OS) {
                    s.latest = None;
                    s.url = None;
                    s.last_check = 0;
                }
                let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
                if testing || now.saturating_sub(s.last_check) >= DAY {
                    if let Some(answer) = fetch(slug, current) {
                        // None: the site has nothing for this OS. Kept, so it isn't asked again today.
                        (s.latest, s.url) = answer.unzip();
                        s.os = Some(OS.to_owned());
                        s.last_check = now;
                        s.save(file.as_ref());
                    }
                }
                let (Some(latest), Some(url)) = (s.latest, s.url) else { return };
                let skipped = !testing && s.skipped.as_deref() == Some(latest.as_str());
                if is_newer(&latest, current) && !skipped {
                    if let Ok(mut f) = found.lock() {
                        *f = Some(Found { latest, url });
                    }
                    ctx.request_repaint();
                }
            });
        drop(spawned);
    }

    fn save(&self, change: impl FnOnce(&mut Settings)) {
        let file = settings_file(self.name);
        let mut s = Settings::load(file.as_ref());
        change(&mut s);
        s.save(file.as_ref());
    }
}

/// Numeric dotted-version compare: "0.10.0" is newer than "0.9.0".
pub fn is_newer(latest: &str, current: &str) -> bool {
    let parts = |v: &str| -> Vec<u64> {
        let v = v.trim().trim_start_matches(['v', 'V']);
        let v = v.split(['-', '+']).next().unwrap_or_default();
        v.split('.').map(|n| n.parse().unwrap_or(0)).collect()
    };
    let (a, b) = (parts(latest), parts(current));
    for i in 0..a.len().max(b.len()) {
        let (x, y) = (a.get(i).copied().unwrap_or(0), b.get(i).copied().unwrap_or(0));
        if x != y {
            return x > y;
        }
    }
    false
}

#[derive(Default)]
struct Settings {
    last_check: u64,
    latest: Option<String>,
    url: Option<String>,
    skipped: Option<String>,
    off: bool,
    /// The OS `latest` and `url` are for; None in files from before website#239.
    os: Option<String>,
}

impl Settings {
    fn load(file: Option<&PathBuf>) -> Self {
        let Some(v) = file
            .and_then(|f| std::fs::read_to_string(f).ok())
            .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        else {
            return Self::default();
        };
        let text = |k: &str| v.get(k).and_then(|x| x.as_str()).map(str::to_owned);
        Self {
            last_check: v.get("last_check").and_then(|x| x.as_u64()).unwrap_or(0),
            latest: text("latest"),
            url: text("url").filter(|u| u.starts_with("https://")),
            skipped: text("skipped"),
            off: v.get("off").and_then(|x| x.as_bool()).unwrap_or(false),
            os: text("os"),
        }
    }

    fn save(&self, file: Option<&PathBuf>) {
        let Some(file) = file else { return };
        if let Some(dir) = file.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let v = serde_json::json!({
            "last_check": self.last_check,
            "latest": self.latest,
            "url": self.url,
            "skipped": self.skipped,
            "off": self.off,
            "os": self.os,
        });
        let _ = std::fs::write(file, v.to_string());
    }
}

/// `~/Library/Application Support/SpaceKidLabs/<name>/updates.json` on macOS,
/// `%APPDATA%\SpaceKidLabs\<name>\updates.json` on Windows.
fn settings_file(name: &str) -> Option<PathBuf> {
    #[cfg(target_os = "windows")]
    let base = std::env::var_os("APPDATA").map(PathBuf::from);
    #[cfg(target_os = "macos")]
    let base = std::env::var_os("HOME").map(|h| PathBuf::from(h).join("Library/Application Support"));
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")));
    base.map(|b| b.join("SpaceKidLabs").join(name).join("updates.json"))
}

/// The site's answer for this OS: `Some(Some((latest, url)))`, `Some(None)` when it has
/// no build for this OS (`latest` or `url` null), `None` when it can't be reached or
/// answers something unexpected.
fn fetch(slug: &str, current: &str) -> Option<Option<(String, String)>> {
    let mut cmd = Command::new(if cfg!(windows) { "curl.exe" } else { "curl" });
    cmd.args(["-fsSL", "--max-time", "10", &request_url(slug, current)]);
    hide_window(&mut cmd);
    let out = cmd.output().ok()?;
    if !out.status.success() {
        return None;
    }
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).ok()?;
    Some(parse_answer(&v))
}

fn request_url(slug: &str, current: &str) -> String {
    // A version is digits and dots (maybe a -suffix); keep the URL plain whatever it holds.
    let v: String = current.chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-')).collect();
    format!("{API}{slug}?v={v}&os={OS}")
}

/// `latest` and `url` as the site gave them (it picked the build for our OS). None when
/// either is missing or null, or the URL isn't one of ours on GitHub.
fn parse_answer(v: &serde_json::Value) -> Option<(String, String)> {
    let latest = v.get("latest")?.as_str()?.to_owned();
    let url = v.get("url")?.as_str()?.to_owned();
    // Only ever open a GitHub page or download of ours.
    if !url.starts_with("https://github.com/SpacekidLabs/") {
        return None;
    }
    Some((latest, url))
}

fn open_url(url: &str) {
    let mut cmd = if cfg!(target_os = "macos") {
        let mut c = Command::new("open");
        c.arg(url);
        c
    } else if cfg!(windows) {
        let mut c = Command::new("rundll32");
        c.args(["url.dll,FileProtocolHandler", url]);
        c
    } else {
        let mut c = Command::new("xdg-open");
        c.arg(url);
        c
    };
    hide_window(&mut cmd);
    let _ = cmd.spawn();
}

#[cfg(windows)]
fn hide_window(cmd: &mut Command) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    cmd.creation_flags(CREATE_NO_WINDOW);
}

#[cfg(not(windows))]
fn hide_window(_: &mut Command) {}

#[cfg(test)]
mod tests {
    use super::{is_newer, parse_answer, request_url, OS};
    use serde_json::json;

    #[test]
    fn asks_for_this_os() {
        assert_eq!(
            request_url("pv-synth", "0.3.2"),
            format!("https://spacekidlabs.com/api/update/pv-synth?v=0.3.2&os={OS}")
        );
    }

    #[test]
    fn uses_the_answer_as_is() {
        let zip = "https://github.com/SpacekidLabs/pv-synth/releases/download/linux-test/PV-Synth-linux-x64.tar.gz";
        assert_eq!(
            parse_answer(&json!({"latest": "0.3.3", "url": zip, "newer": true})),
            Some(("0.3.3".into(), zip.into()))
        );
        // No build for this OS: no banner.
        assert_eq!(parse_answer(&json!({"latest": null, "url": null, "newer": false})), None);
        assert_eq!(parse_answer(&json!({"latest": "0.3.3"})), None);
        assert_eq!(parse_answer(&json!({"latest": "0.3.3", "url": "https://example.com/x"})), None);
    }

    #[test]
    fn compares_versions_as_numbers() {
        assert!(is_newer("0.10.0", "0.9.0"));
        assert!(is_newer("v1.2.0", "1.1.9"));
        assert!(is_newer("1.1.1", "1.1"));
        assert!(!is_newer("1.1.0", "1.1.0"));
        assert!(!is_newer("1.0.0", "1.1.0"));
        assert!(!is_newer("0.6.0-beta", "0.6.0"));
    }
}
