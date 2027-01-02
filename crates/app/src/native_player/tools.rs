use std::env;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use super::Source;

pub(super) struct Tools {
    pub(super) mpv: PathBuf,
    pub(super) yt_dlp: PathBuf,
    pub(super) streamlink: PathBuf,
    pub(super) node: Option<PathBuf>,
}

impl Tools {
    pub(super) fn discover(source: &Source) -> Result<Self, String> {
        let directories = search_directories(
            env::var_os("LOCALAPPDATA").map(PathBuf::from),
            env::var_os("PATH").as_deref(),
            env::current_dir().ok().as_deref(),
        );
        Self::discover_in(source, &directories)
    }

    fn discover_in(source: &Source, directories: &[PathBuf]) -> Result<Self, String> {
        let mpv = find_tool(directories, "mpv.exe").ok_or_else(|| missing_tool("mpv.exe"))?;
        let yt_dlp = find_tool(directories, "yt-dlp.exe");
        let streamlink = find_tool(directories, "streamlink.exe");
        match source {
            Source::Youtube(_) | Source::KickVod(_) if yt_dlp.is_none() => {
                return Err(missing_tool("yt-dlp.exe"))
            }
            Source::Twitch(_) | Source::KickLive(_) if streamlink.is_none() => {
                return Err(missing_tool("streamlink.exe"))
            }
            _ => {}
        }
        Ok(Self {
            mpv,
            yt_dlp: yt_dlp.unwrap_or_default(),
            streamlink: streamlink.unwrap_or_default(),
            node: find_tool(directories, "node.exe"),
        })
    }
}

fn search_directories(
    local_app_data: Option<PathBuf>,
    path: Option<&OsStr>,
    current_dir: Option<&Path>,
) -> Vec<PathBuf> {
    let mut directories = Vec::new();
    if let Some(local_app_data) = local_app_data.filter(|dir| dir.is_absolute()) {
        let managed = local_app_data.join("Astra").join("MediaTools");
        let scripts = managed.join("v").join("Scripts");
        directories.extend([managed, scripts]);
    }
    let resolved_current = current_dir.and_then(|dir| dir.canonicalize().ok());
    if let Some((path, resolved_current)) = path.zip(resolved_current) {
        // Resolve directory aliases before comparing, but keep the original paths for launch.
        directories.extend(env::split_paths(path).filter(|dir| {
            dir.is_absolute()
                && dir
                    .canonicalize()
                    .is_ok_and(|resolved| resolved != resolved_current)
        }));
    }
    directories
}

fn find_tool(directories: &[PathBuf], name: &str) -> Option<PathBuf> {
    directories
        .iter()
        .map(|dir| dir.join(name))
        .find(|candidate| candidate.is_file())
}

fn missing_tool(name: &str) -> String {
    format!("Native playback requires {name}. Install it in %LOCALAPPDATA%\\Astra\\MediaTools or add its directory to PATH.")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, process, time::SystemTime};

    #[test]
    fn managed_tools_take_precedence_and_paths_exclude_the_current_directory() {
        let timestamp = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = env::temp_dir().join(format!("astra-media-tools-{}-{timestamp}", process::id()));
        let managed = root.join("Astra").join("MediaTools");
        let scripts = managed.join("v").join("Scripts");
        let current = root.join("current");
        let external = root.join("external");
        for dir in [&scripts, &current, &external] {
            fs::create_dir_all(dir).unwrap();
        }
        for file in [
            managed.join("mpv.exe"),
            external.join("mpv.exe"),
            scripts.join("yt-dlp.exe"),
            current.join("streamlink.exe"),
            external.join("node.exe"),
        ] {
            fs::write(file, []).unwrap();
        }
        let path = env::join_paths([
            Path::new(""),
            Path::new("relative"),
            current.as_path(),
            current.join("..").join("current").as_path(),
            external.as_path(),
        ])
        .unwrap();
        let directories = search_directories(Some(root.clone()), Some(&path), Some(&current));
        let youtube = Tools::discover_in(&Source::Youtube(String::new()), &directories).unwrap();
        let twitch = Tools::discover_in(&Source::Twitch(String::new()), &directories);
        let vod = Tools::discover_in(&Source::KickVod(String::new()), &directories).unwrap();
        let live = Tools::discover_in(&Source::KickLive(String::new()), &directories);
        fs::remove_dir_all(&root).unwrap();
        assert_eq!(vod.yt_dlp, youtube.yt_dlp);
        assert!(matches!(live, Err(message) if message.contains("streamlink.exe")));

        assert_eq!(
            directories,
            [managed.clone(), scripts.clone(), external.clone()]
        );
        assert_eq!(youtube.mpv, managed.join("mpv.exe"));
        assert_eq!(youtube.yt_dlp, scripts.join("yt-dlp.exe"));
        assert_eq!(youtube.streamlink, PathBuf::new());
        assert_eq!(youtube.node, Some(external.join("node.exe")));
        assert!(matches!(twitch, Err(message) if message.contains("streamlink.exe")));
    }
}
