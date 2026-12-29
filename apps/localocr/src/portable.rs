use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortablePaths {
    pub model_dir: PathBuf,
    pub runtime_dir: PathBuf,
    pub appdata: PathBuf,
    pub localappdata: PathBuf,
}

pub fn apply_from_exe() -> bool {
    let Ok(executable) = std::env::current_exe() else {
        return false;
    };
    let Some(paths) = resolve_portable_paths(&executable, |path| path.exists()) else {
        return false;
    };
    apply_paths(&paths)
}

pub fn resolve_portable_paths(
    executable: &Path,
    path_exists: impl Fn(&Path) -> bool,
) -> Option<PortablePaths> {
    let root = executable.parent()?;
    let marker = root.join("PORTABLE.txt");
    if !path_exists(&marker) {
        return None;
    }
    let config = root.join("config");
    Some(PortablePaths {
        model_dir: root.join("models"),
        runtime_dir: root.join("runtimes"),
        appdata: config.join("AppData"),
        localappdata: config.join("LocalAppData"),
    })
}

fn apply_paths(paths: &PortablePaths) -> bool {
    for dir in [
        &paths.model_dir,
        &paths.runtime_dir,
        &paths.appdata,
        &paths.localappdata,
    ] {
        if fs::create_dir_all(dir).is_err() {
            return false;
        }
    }
    unsafe {
        std::env::set_var("LOCALOCR_MODEL_DIR", &paths.model_dir);
        std::env::set_var("LOCALOCR_RUNTIME_DIR", &paths.runtime_dir);
        std::env::set_var("APPDATA", &paths.appdata);
        std::env::set_var("LOCALAPPDATA", &paths.localappdata);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::resolve_portable_paths;
    use std::path::{Path, PathBuf};

    #[test]
    fn resolves_paths_only_when_marker_and_models_exist() {
        let exe = PathBuf::from("D:\\Apps\\LocalOCR\\LocalOCR.exe");
        let expected_root = Path::new("D:\\Apps\\LocalOCR");
        let marker_path = expected_root.join("PORTABLE.txt");
        let exists = |path: &Path| path == marker_path;
        let paths = resolve_portable_paths(&exe, exists).expect("portable paths");
        assert_eq!(paths.model_dir, expected_root.join("models"));
        assert_eq!(paths.runtime_dir, expected_root.join("runtimes"));
        assert_eq!(paths.appdata, expected_root.join("config\\AppData"));
        assert_eq!(
            paths.localappdata,
            expected_root.join("config\\LocalAppData")
        );

        let no_marker = |_: &Path| false;
        assert!(resolve_portable_paths(&exe, no_marker).is_none());
    }
}
