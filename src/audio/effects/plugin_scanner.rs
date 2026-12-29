use std::{
    fs,
    path::{Path, PathBuf},
    sync::mpsc::{self, Receiver},
    time::Duration,
};

use super::{
    plugin_host::Bridge,
    plugin_registry::{self, Format, Plugin},
};

pub fn scan() -> Receiver<Vec<Plugin>> {
    let (send, receive) = mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let mut paths = Vec::new();
        for root in search_roots() {
            collect(&root, &mut paths, 0);
        }
        paths.sort_unstable();
        paths.dedup();
        let mut plugins = Vec::new();
        for (path, format) in paths {
            let found = Bridge::start(format, "scan", &path).and_then(|mut bridge| {
                let bytes = bridge.response(Duration::from_secs(3))?;
                let entries = serde_json::from_slice::<Vec<Plugin>>(&bytes)?;
                if entries.is_empty() {
                    return Err("Bundle has no audio plugin classes".into());
                }
                Ok(entries)
            });
            match found {
                Ok(items) => plugins.extend(items),
                Err(error) => plugins.push(Plugin {
                    name: path
                        .file_stem()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .into(),
                    id: path.to_string_lossy().into(),
                    vendor: String::new(),
                    category: "External".into(),
                    format,
                    path,
                    parameters: Vec::new(),
                    state: Vec::new(),
                    unavailable: Some(error.to_string()),
                }),
            }
        }
        let mut plugins = plugin_registry::replace(plugins);
        plugins.sort_by_cached_key(|plugin| plugin.name.to_lowercase());
        let _ = send.send(plugins);
    });
    receive
}

fn search_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(paths) = std::env::var_os("CLAP_PATH") {
        roots.extend(std::env::split_paths(&paths));
    }
    if cfg!(target_os = "macos") {
        roots.extend(
            [
                "/Library/Audio/Plug-Ins/CLAP",
                "/Library/Audio/Plug-Ins/VST3",
            ]
            .map(PathBuf::from),
        );
        if let Some(home) = std::env::home_dir() {
            roots.extend(
                ["Library/Audio/Plug-Ins/CLAP", "Library/Audio/Plug-Ins/VST3"]
                    .map(|p| home.join(p)),
            );
        }
    } else if cfg!(target_os = "windows") {
        for key in ["COMMONPROGRAMFILES", "LOCALAPPDATA"] {
            if let Some(root) = std::env::var_os(key).map(PathBuf::from) {
                roots.extend([
                    root.join("CLAP"),
                    root.join("VST3"),
                    root.join("Programs/Common/CLAP"),
                    root.join("Programs/Common/VST3"),
                ]);
            }
        }
    } else {
        roots.extend(
            [
                "/usr/lib/clap",
                "/usr/local/lib/clap",
                "/usr/lib/vst3",
                "/usr/local/lib/vst3",
            ]
            .map(PathBuf::from),
        );
        if let Some(home) = std::env::home_dir() {
            roots.extend([home.join(".clap"), home.join(".vst3")]);
        }
    }
    roots
}

fn collect(root: &Path, paths: &mut Vec<(PathBuf, Format)>, depth: u8) {
    if depth > 12 || paths.len() >= 2048 {
        return;
    }
    match root.extension().and_then(|ext| ext.to_str()) {
        Some(ext) if ext.eq_ignore_ascii_case("clap") => {
            if let Ok(path) = root.canonicalize() {
                paths.push((path, Format::Clap));
            }
        }
        Some(ext) if ext.eq_ignore_ascii_case("vst3") => {
            if let Ok(path) = root.canonicalize() {
                paths.push((path, Format::Vst3));
            }
        }
        // A plugin nested inside an Audio Unit or application bundle is implementation detail.
        Some("component" | "app") => {}
        _ => {
            if let Ok(entries) = fs::read_dir(root) {
                for entry in entries.flatten() {
                    if entry.file_type().is_ok_and(|kind| !kind.is_symlink())
                        || matches!(
                            entry.path().extension().and_then(|ext| ext.to_str()),
                            Some("clap" | "vst3")
                        )
                    {
                        collect(&entry.path(), paths, depth + 1);
                    }
                }
            }
        }
    }
}
