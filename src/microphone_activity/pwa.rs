//! Chromium web apps (PWAs) on Linux, named by the process that runs them.
//!
//! An installed web app runs in a window of the browser's own process: Chrome
//! starts `chrome --app-id=<extension id>`, and the web app's window carries
//! that app's desktop entry (`StartupWMClass=chrome-<id>-Profile_1`). Asking
//! the compositor for the window is not portable — KDE and GNOME report no
//! window list on Wayland — but the microphone's capture stream names the
//! browser, and the stream's process is a child of the process that was
//! started with `--app-id`. Walking up to it names the web app, so a Teams
//! call in the Teams PWA is the Teams app's call rather than an anonymous
//! browser page.
//!
//! Only the app ID is read from the command line, and only the `Name=` line
//! of the app's own desktop entry: neither is logged or stored.

use std::path::{Path, PathBuf};

/// How far up the process tree to look: Chrome's audio service is a direct
/// child of its browser process, with a launcher or shell above it.
const PARENT_DEPTH: usize = 4;

/// The Chromium browsers that launch an installed web app with `--app-id`.
const CHROMIUM_BINARIES: &[&str] = &[
    "chrome",
    "google-chrome",
    "google-chrome-stable",
    "chromium",
    "chromium-browser",
    "msedge",
    "microsoft-edge",
    "microsoft-edge-stable",
    "brave",
    "brave-browser",
    "vivaldi",
    "vivaldi-bin",
    "vivaldi-stable",
    "vivaldi-snapshot",
];

/// The installed web apps Hex names as the app they stand in for, matched on
/// the desktop entry's `Name` (lowercase). A web app Hex does not know stays
/// the browser's own page, which detection already handles.
const KNOWN_WEB_APPS: &[(&str, &str)] = &[
    ("microsoft teams", "com.microsoft.teams2"),
    ("teams (work or school)", "com.microsoft.teams2"),
];

/// An installed web app, as the call app it stands in for.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct WebApp {
    /// The canonical bundle identifier of the app the web app is.
    pub(crate) canonical_bundle_id: &'static str,
    /// The name the web app's own desktop entry gives it.
    pub(crate) name: String,
}

/// Whether `binary` is a Chromium browser that runs installed web apps.
pub(crate) fn is_chromium_binary(binary: &str) -> bool {
    let binary = binary.to_ascii_lowercase();
    CHROMIUM_BINARIES.contains(&binary.as_str())
}

/// The web app the process `pid` runs, when it runs one Hex knows.
pub(crate) fn web_app(pid: i32) -> Option<WebApp> {
    let dirs = desktop_dirs();
    web_app_with(
        pid,
        |pid| std::fs::read(format!("/proc/{pid}/cmdline")).ok(),
        parent_pid,
        |app_id| desktop_entry_name(app_id, &dirs),
    )
}

/// [`web_app`] with its process tree and desktop entries given, so tests name
/// a web app without starting one.
fn web_app_with(
    pid: i32,
    cmdline_of: impl Fn(i32) -> Option<Vec<u8>>,
    parent_of: impl Fn(i32) -> Option<i32>,
    name_of: impl Fn(&str) -> Option<String>,
) -> Option<WebApp> {
    let app_id = app_id_of(pid, cmdline_of, parent_of)?;
    let name = name_of(&app_id)?;
    let canonical_bundle_id = known_web_app(&name)?;
    Some(WebApp {
        canonical_bundle_id,
        name,
    })
}

/// The `--app-id` of the nearest process above `pid` that names one.
fn app_id_of(
    pid: i32,
    cmdline_of: impl Fn(i32) -> Option<Vec<u8>>,
    parent_of: impl Fn(i32) -> Option<i32>,
) -> Option<String> {
    let mut current = Some(pid);
    for _ in 0..=PARENT_DEPTH {
        let pid = current?;
        if let Some(app_id) = cmdline_of(pid).as_deref().and_then(app_id_in) {
            return Some(app_id);
        }
        current = parent_of(pid);
    }
    None
}

/// The value of `--app-id=` in a process's command line.
///
/// Chrome rewrites its own command line, so the browser process that runs an
/// installed web app reports `/opt/google/chrome/chrome --profile-directory=
/// Profile 1 --app-id=<id>` as **one** space-separated argument rather than
/// NUL-separated ones. Both shapes are read as the same words.
fn app_id_in(cmdline: &[u8]) -> Option<String> {
    String::from_utf8_lossy(cmdline)
        .split(|character: char| character.is_whitespace() || character == '\0')
        .find_map(|argument| argument.strip_prefix("--app-id="))
        .map(str::trim)
        .filter(|app_id| !app_id.is_empty())
        .map(str::to_owned)
}

/// The parent pid of `pid`, from `/proc`; `None` when it has exited.
fn parent_pid(pid: i32) -> Option<i32> {
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    status
        .lines()
        .find_map(|line| line.strip_prefix("PPid:"))
        .and_then(|parent| parent.trim().parse().ok())
        .filter(|parent| *parent > 0)
}

/// The desktop entry `Name` of the web app whose Chrome or Edge app ID is
/// `app_id`, from the first entry named `chrome-<id>-…` or `msedge-<id>-…`.
fn desktop_entry_name(app_id: &str, dirs: &[PathBuf]) -> Option<String> {
    for dir in dirs {
        for prefix in ["chrome-", "msedge-"] {
            let Some(entry) = entry_named(dir, &format!("{prefix}{app_id}-")) else {
                continue;
            };
            if let Some(name) = std::fs::read_to_string(&entry)
                .ok()
                .as_deref()
                .and_then(entry_name)
            {
                return Some(name);
            }
        }
    }
    None
}

/// The first `.desktop` file in `dir` whose file name starts with `prefix`.
fn entry_named(dir: &Path, prefix: &str) -> Option<PathBuf> {
    let mut entries: Vec<PathBuf> = std::fs::read_dir(dir)
        .ok()?
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension == "desktop")
                && path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with(prefix))
        })
        .collect();
    entries.sort();
    entries.into_iter().next()
}

/// The `Name` of a desktop entry's `[Desktop Entry]` group, without the
/// `Name[xx]` translations.
fn entry_name(contents: &str) -> Option<String> {
    let mut in_group = false;
    for line in contents.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_group = line == "[Desktop Entry]";
            continue;
        }
        if !in_group {
            continue;
        }
        if let Some(name) = line.strip_prefix("Name=") {
            let name = name.trim();
            if !name.is_empty() {
                return Some(name.to_owned());
            }
        }
    }
    None
}

/// The web app a desktop entry's name names, when Hex knows it.
fn known_web_app(name: &str) -> Option<&'static str> {
    let name = name.to_ascii_lowercase();
    KNOWN_WEB_APPS
        .iter()
        .find(|(known, _)| name.contains(known))
        .map(|(_, canonical)| *canonical)
}

/// Where installed applications' desktop entries live, in XDG order.
fn desktop_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    match std::env::var_os("XDG_DATA_HOME") {
        Some(data_home) => dirs.push(PathBuf::from(data_home).join("applications")),
        None => {
            if let Some(home) = std::env::var_os("HOME") {
                dirs.push(PathBuf::from(home).join(".local/share/applications"));
            }
        }
    }
    // Flatpak exports its entries outside `XDG_DATA_DIRS`.
    dirs.push(PathBuf::from("/var/lib/flatpak/exports/share/applications"));
    let data_dirs =
        std::env::var("XDG_DATA_DIRS").unwrap_or_else(|_| "/usr/local/share:/usr/share".to_owned());
    dirs.extend(
        data_dirs
            .split(':')
            .filter(|dir| !dir.is_empty())
            .map(|dir| PathBuf::from(dir).join("applications")),
    );
    dirs
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The command line Chrome is started with for the Teams PWA, as
    /// `/proc/<pid>/cmdline` really reports it: Chrome rewrites its own
    /// command line, so the arguments arrive as one space-separated string.
    fn teams_cmdline() -> Vec<u8> {
        b"/opt/google/chrome/chrome --profile-directory=Profile 1 --app-id=ompifgpmddkgmclendfeacglnodjjndh\0"
            .to_vec()
    }

    /// Chrome's audio service, which is what holds the microphone.
    fn audio_service_cmdline() -> Vec<u8> {
        b"/opt/google/chrome/chrome\0--type=utility\0--utility-sub-type=audio.mojom.AudioService\0"
            .to_vec()
    }

    const TEAMS_ENTRY: &str = "\
[Desktop Entry]
Version=1.0
Name=Microsoft Teams (PWA)
Name[de]=Microsoft Teams (PWA)
Exec=/opt/google/chrome/google-chrome \"--profile-directory=Profile 1\" --app-id=ompifgpmddkgmclendfeacglnodjjndh %U
StartupWMClass=chrome-ompifgpmddkgmclendfeacglnodjjndh-Profile_1
";

    #[test]
    fn the_audio_service_names_the_web_app_above_it() {
        // 41 is Chrome's audio service, 40 the browser it belongs to.
        let app = web_app_with(
            41,
            |pid| match pid {
                41 => Some(audio_service_cmdline()),
                40 => Some(teams_cmdline()),
                _ => None,
            },
            |pid| (pid == 41).then_some(40),
            |app_id| {
                assert_eq!(app_id, "ompifgpmddkgmclendfeacglnodjjndh");
                entry_name(TEAMS_ENTRY)
            },
        )
        .unwrap();
        assert_eq!(app.canonical_bundle_id, "com.microsoft.teams2");
        assert_eq!(app.name, "Microsoft Teams (PWA)");
    }

    #[test]
    fn a_browser_without_a_web_app_stays_the_browser() {
        let app = web_app_with(
            41,
            |_| Some(audio_service_cmdline()),
            |_| Some(1),
            |_| panic!("no app ID, so no desktop entry is read"),
        );
        assert_eq!(app, None);
    }

    #[test]
    fn an_unknown_web_app_is_left_to_the_browser() {
        let app = web_app_with(
            41,
            |_| Some(teams_cmdline()),
            |_| None,
            |_| Some("Some Intranet (PWA)".to_owned()),
        );
        assert_eq!(app, None);
    }

    #[test]
    fn the_app_id_is_read_from_the_command_line_only() {
        assert_eq!(
            app_id_in(&teams_cmdline()).as_deref(),
            Some("ompifgpmddkgmclendfeacglnodjjndh"),
            "Chrome's rewritten, space-separated command line"
        );
        assert_eq!(
            app_id_in(b"/opt/google/chrome/chrome\0--app-id=ompifgpmddkgmclendfeacglnodjjndh\0")
                .as_deref(),
            Some("ompifgpmddkgmclendfeacglnodjjndh"),
            "an unrewritten, NUL-separated command line"
        );
        assert_eq!(app_id_in(&audio_service_cmdline()), None);
        assert_eq!(app_id_in(b"chrome\0--app-id=\0"), None, "empty");
        assert_eq!(app_id_in(b"chrome\0--app-idd=abc\0"), None, "prefix only");
    }

    #[test]
    fn a_desktop_entry_names_the_app_without_its_translations() {
        assert_eq!(
            entry_name(TEAMS_ENTRY).as_deref(),
            Some("Microsoft Teams (PWA)")
        );
        assert_eq!(entry_name("[Desktop Entry]\nName[de]=Teams\n"), None);
        assert_eq!(entry_name("[Desktop Action new]\nName=New\n"), None);
    }

    #[test]
    fn the_web_app_is_found_by_its_app_id_in_a_desktop_directory() {
        let dir = std::env::temp_dir().join(format!("hex-pwa-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("chrome-ompifgpmddkgmclendfeacglnodjjndh-Profile_1.desktop"),
            TEAMS_ENTRY,
        )
        .unwrap();
        let dirs = [dir.clone()];
        assert_eq!(
            desktop_entry_name("ompifgpmddkgmclendfeacglnodjjndh", &dirs).as_deref(),
            Some("Microsoft Teams (PWA)")
        );
        assert_eq!(desktop_entry_name("unknownappid", &dirs), None);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn teams_is_the_app_its_web_app_stands_in_for() {
        assert_eq!(
            known_web_app("Microsoft Teams (PWA)"),
            Some("com.microsoft.teams2")
        );
        assert_eq!(
            known_web_app("Teams (work or school)"),
            Some("com.microsoft.teams2")
        );
        assert_eq!(known_web_app("Slack"), None);
        // The canonical id resolves back to the Teams app, never a browser.
        assert_eq!(
            crate::microphone_activity::canonical_bundle_id_for("com.microsoft.teams2", None),
            Some("com.microsoft.teams2")
        );
        assert!(!crate::microphone_activity::is_browser_id(Some(
            "com.microsoft.teams2"
        )));
    }

    #[test]
    fn only_chromium_browsers_run_installed_web_apps_this_way() {
        assert!(is_chromium_binary("chrome"));
        assert!(is_chromium_binary("msedge"));
        assert!(is_chromium_binary("Brave"));
        assert!(!is_chromium_binary("firefox"));
        assert!(!is_chromium_binary("hex"));
    }
}
