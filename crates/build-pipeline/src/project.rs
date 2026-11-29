//! Host-side project inspection and path mapping helpers.

use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// If `path` points *at* an Xcode container (`Runner.xcodeproj` /
/// `Runner.xcworkspace`), return the directory that contains it; otherwise
/// return `path` unchanged. Users often pick the `.xcodeproj` itself as the
/// "project directory".
pub fn strip_xcode_container(path: &Path) -> PathBuf {
    let is_container = path.extension().and_then(|e| e.to_str()).is_some_and(|e| {
        e.eq_ignore_ascii_case("xcodeproj") || e.eq_ignore_ascii_case("xcworkspace")
    });
    match (is_container, path.parent()) {
        (true, Some(parent)) if !parent.as_os_str().is_empty() => parent.to_path_buf(),
        _ => path.to_path_buf(),
    }
}

/// The Flutter project root to try when `dir` is a Flutter app's `ios/` folder
/// (the caller confirms by checking for `pubspec.yaml` there).
pub fn flutter_root_candidate(dir: &Path) -> Option<PathBuf> {
    let name = dir.file_name()?.to_str()?;
    if !name.eq_ignore_ascii_case("ios") {
        return None;
    }
    dir.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(Path::to_path_buf)
}

/// Kind of Xcode container passed to `xcodebuild`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum XcodeContainerKind {
    /// `-workspace X.xcworkspace`
    Workspace,
    /// `-project X.xcodeproj`
    Project,
}

/// The Xcode workspace / project to build, relative to the project root.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct XcodeContainer {
    pub kind: XcodeContainerKind,
    /// POSIX path relative to the project root, e.g. `ios/Runner.xcworkspace`.
    pub path: String,
    /// POSIX directory containing the container (`""` for the root, `"ios"`, ...).
    pub dir: String,
    /// File stem (`Runner`), used as the default scheme.
    pub name: String,
    /// A `Podfile` lives next to the container.
    pub has_podfile: bool,
}

impl XcodeContainer {
    /// `-workspace` or `-project`.
    pub fn flag(&self) -> &'static str {
        match self.kind {
            XcodeContainerKind::Workspace => "-workspace",
            XcodeContainerKind::Project => "-project",
        }
    }
}

fn split_dir(entry: &str) -> (&str, &str) {
    match entry.rsplit_once('/') {
        Some((d, f)) => (d, f),
        None => ("", entry),
    }
}

/// Choose the Xcode container from a list of POSIX entry paths found at the
/// project root and in `ios/` (e.g. `["Demo.xcodeproj", "Podfile"]`).
///
/// Rules: the root directory wins over `ios/`; within a directory a
/// `.xcworkspace` wins over a `.xcodeproj`; a `.xcodeproj` next to a `Podfile`
/// becomes the workspace `pod install` will generate (`<stem>.xcworkspace`).
pub fn choose_xcode_container(entries: &[String]) -> Option<XcodeContainer> {
    for dir in ["", "ios"] {
        let in_dir: Vec<&str> = entries
            .iter()
            .filter(|e| split_dir(e).0 == dir)
            .map(|e| split_dir(e).1)
            .collect();
        let has_podfile = in_dir.contains(&"Podfile");
        let mut workspaces: Vec<&str> = in_dir
            .iter()
            .copied()
            .filter(|f| f.ends_with(".xcworkspace"))
            .collect();
        let mut projects: Vec<&str> = in_dir
            .iter()
            .copied()
            .filter(|f| f.ends_with(".xcodeproj"))
            .collect();
        workspaces.sort_unstable();
        projects.sort_unstable();
        let make = |kind, file: &str| {
            let name = file
                .rsplit_once('.')
                .map(|(stem, _)| stem)
                .unwrap_or(file)
                .to_string();
            XcodeContainer {
                kind,
                path: if dir.is_empty() {
                    file.to_string()
                } else {
                    format!("{dir}/{file}")
                },
                dir: dir.to_string(),
                name,
                has_podfile,
            }
        };
        if let Some(ws) = workspaces.first() {
            return Some(make(XcodeContainerKind::Workspace, ws));
        }
        if let Some(proj) = projects.first() {
            if has_podfile {
                let stem = proj.trim_end_matches(".xcodeproj");
                return Some(make(
                    XcodeContainerKind::Workspace,
                    &format!("{stem}.xcworkspace"),
                ));
            }
            return Some(make(XcodeContainerKind::Project, proj));
        }
    }
    None
}

/// List the entries of `project_dir` and `project_dir/ios` as POSIX paths.
pub async fn list_project_entries(project_dir: &Path) -> std::io::Result<Vec<String>> {
    let mut out = Vec::new();
    for sub in ["", "ios"] {
        let dir = if sub.is_empty() {
            project_dir.to_path_buf()
        } else {
            project_dir.join(sub)
        };
        let mut rd = match tokio::fs::read_dir(&dir).await {
            Ok(rd) => rd,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && !sub.is_empty() => continue,
            Err(e) => return Err(e),
        };
        while let Some(entry) = rd.next_entry().await? {
            let name = entry.file_name().to_string_lossy().into_owned();
            out.push(if sub.is_empty() {
                name
            } else {
                format!("{sub}/{name}")
            });
        }
    }
    Ok(out)
}

/// SHA-256 fingerprint of `Podfile` + `Podfile.lock` (hex). `pod install` is only
/// re-run when this changes (or when `Pods/` is missing / out of sync).
pub fn pod_fingerprint(podfile: &[u8], lock: Option<&[u8]>) -> String {
    let mut h = Sha256::new();
    h.update(b"Podfile\0");
    h.update(podfile);
    h.update(b"\0Podfile.lock\0");
    if let Some(lock) = lock {
        h.update(lock);
    }
    hex::encode(h.finalize())
}

/// Read `dir/Podfile` (+ lock) and fingerprint it; `None` when there is no Podfile.
pub async fn read_pod_fingerprint(dir: &Path) -> std::io::Result<Option<String>> {
    let podfile = match tokio::fs::read(dir.join("Podfile")).await {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let lock = match tokio::fs::read(dir.join("Podfile.lock")).await {
        Ok(b) => Some(b),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e),
    };
    Ok(Some(pod_fingerprint(&podfile, lock.as_deref())))
}

/// Join a POSIX relative path onto a host path component by component.
pub fn join_posix(base: &Path, rel: &str) -> PathBuf {
    let mut p = base.to_path_buf();
    for part in rel.split('/').filter(|s| !s.is_empty() && *s != ".") {
        p.push(part);
    }
    p
}

/// Map a file reported by the remote toolchain back onto the host project.
///
/// Relative paths are resolved against the workspace root; absolute paths must lie
/// inside `remote_workspace`.
pub fn map_remote_to_host(
    remote_file: &str,
    remote_workspace: &str,
    project_dir: &Path,
) -> Option<PathBuf> {
    if remote_file.is_empty() {
        return None;
    }
    let rel = if remote_file.starts_with('/') {
        let ws = remote_workspace.trim_end_matches('/');
        let rest = remote_file.strip_prefix(ws)?;
        rest.strip_prefix('/')?
    } else {
        remote_file
    };
    if rel.split('/').any(|c| c == "..") {
        return None;
    }
    Some(join_posix(project_dir, rel))
}

fn normalized(p: &Path) -> Vec<String> {
    p.components()
        .filter_map(|c| match c {
            Component::CurDir => None,
            other => Some(other.as_os_str().to_string_lossy().to_lowercase()),
        })
        .collect()
}

/// A Windows directory shared into the guest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharedFolder {
    pub host: PathBuf,
    pub guest: String,
}

impl SharedFolder {
    /// Host path corresponding to the guest path `guest_path`, if it lies inside
    /// the shared folder.
    pub fn guest_to_host(&self, guest_path: &str) -> Option<PathBuf> {
        let g = self.guest.trim_end_matches('/');
        let rest = guest_path.strip_prefix(g)?;
        if !(rest.is_empty() || rest.starts_with('/')) {
            return None;
        }
        Some(join_posix(&self.host, rest))
    }

    /// Whether the host project directory *is* the remote workspace (seen through
    /// the shared folder), in which case no sync is needed.
    pub fn is_same_dir(&self, project_dir: &Path, remote_workspace: &str) -> bool {
        self.guest_to_host(remote_workspace)
            .map(|h| normalized(&h) == normalized(project_dir))
            .unwrap_or(false)
    }
}

/// New unique, sortable build id: `YYYYMMDD-HHMMSS-xxxxxxxx`.
pub fn generate_build_id() -> String {
    let ts = chrono::Utc::now().format("%Y%m%d-%H%M%S");
    let rand = uuid::Uuid::new_v4().simple().to_string();
    format!("{ts}-{}", &rand[..8])
}

/// Whether `id` is safe to use as a file / directory name and inside shell scripts.
pub fn is_valid_build_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn normalizes_xcode_container_and_ios_dir() {
        let proj = Path::new("/home/me/driveapp/ios/Runner.xcodeproj");
        let ios = strip_xcode_container(proj);
        assert_eq!(ios, Path::new("/home/me/driveapp/ios"));
        assert_eq!(
            strip_xcode_container(Path::new("/a/App.XCWORKSPACE")),
            Path::new("/a")
        );
        assert_eq!(
            strip_xcode_container(Path::new("/a/app")),
            Path::new("/a/app")
        );
        assert_eq!(
            flutter_root_candidate(&ios),
            Some(PathBuf::from("/home/me/driveapp"))
        );
        assert_eq!(flutter_root_candidate(Path::new("/a/app")), None);
        assert_eq!(flutter_root_candidate(Path::new("ios")), None);
    }

    #[test]
    fn container_selection() {
        let c =
            choose_xcode_container(&v(&["Demo.xcodeproj", "Demo.xcworkspace", "Podfile"])).unwrap();
        assert_eq!(c.kind, XcodeContainerKind::Workspace);
        assert_eq!(c.path, "Demo.xcworkspace");
        assert_eq!(c.name, "Demo");
        assert!(c.has_podfile);
        assert_eq!(c.flag(), "-workspace");

        let c = choose_xcode_container(&v(&["Demo.xcodeproj", "README.md"])).unwrap();
        assert_eq!(c.kind, XcodeContainerKind::Project);
        assert_eq!(c.flag(), "-project");
        assert!(!c.has_podfile);

        let c = choose_xcode_container(&v(&["Demo.xcodeproj", "Podfile"])).unwrap();
        assert_eq!(c.kind, XcodeContainerKind::Workspace);
        assert_eq!(c.path, "Demo.xcworkspace");

        let c = choose_xcode_container(&v(&[
            "pubspec.yaml",
            "lib",
            "ios/Runner.xcodeproj",
            "ios/Runner.xcworkspace",
            "ios/Podfile",
        ]))
        .unwrap();
        assert_eq!(c.path, "ios/Runner.xcworkspace");
        assert_eq!(c.dir, "ios");
        assert_eq!(c.name, "Runner");

        assert!(choose_xcode_container(&v(&["pubspec.yaml"])).is_none());
    }

    #[test]
    fn fingerprint_changes_with_lock() {
        let a = pod_fingerprint(b"platform :ios", None);
        let b = pod_fingerprint(b"platform :ios", Some(b"PODS:"));
        assert_ne!(a, b);
        assert_eq!(a.len(), 64);
        assert_eq!(a, pod_fingerprint(b"platform :ios", None));
    }

    #[tokio::test]
    async fn reads_fingerprint_and_entries() {
        let dir = tempfile::tempdir().unwrap();
        assert!(read_pod_fingerprint(dir.path()).await.unwrap().is_none());
        std::fs::write(dir.path().join("Podfile"), "platform :ios, '13.0'").unwrap();
        let f1 = read_pod_fingerprint(dir.path()).await.unwrap().unwrap();
        std::fs::write(dir.path().join("Podfile.lock"), "PODS:").unwrap();
        let f2 = read_pod_fingerprint(dir.path()).await.unwrap().unwrap();
        assert_ne!(f1, f2);

        std::fs::create_dir(dir.path().join("ios")).unwrap();
        std::fs::create_dir(dir.path().join("ios").join("Runner.xcworkspace")).unwrap();
        let mut entries = list_project_entries(dir.path()).await.unwrap();
        entries.sort();
        assert_eq!(
            entries,
            v(&["Podfile", "Podfile.lock", "ios", "ios/Runner.xcworkspace"])
        );
    }

    #[test]
    fn remote_to_host_mapping() {
        let proj = PathBuf::from(r"C:\dev\app");
        assert_eq!(
            map_remote_to_host("/Users/u/ws/lib/main.dart", "/Users/u/ws", &proj),
            Some(proj.join("lib").join("main.dart"))
        );
        assert_eq!(
            map_remote_to_host("lib/main.dart", "/Users/u/ws/", &proj),
            Some(proj.join("lib").join("main.dart"))
        );
        assert_eq!(
            map_remote_to_host("/Users/u/other/x.swift", "/Users/u/ws", &proj),
            None
        );
        assert_eq!(
            map_remote_to_host("/Users/u/wsx/x.swift", "/Users/u/ws", &proj),
            None
        );
        assert_eq!(map_remote_to_host("../x", "/Users/u/ws", &proj), None);
    }

    #[test]
    fn shared_folder_mapping() {
        let sf = SharedFolder {
            host: PathBuf::from(r"C:\shared"),
            guest: "/Users/user/winios-shared".into(),
        };
        assert_eq!(
            sf.guest_to_host("/Users/user/winios-shared/workspace"),
            Some(PathBuf::from(r"C:\shared").join("workspace"))
        );
        assert_eq!(sf.guest_to_host("/Users/user/winios-sharedX"), None);
        assert!(sf.is_same_dir(
            &PathBuf::from(r"C:\shared").join("workspace"),
            "/Users/user/winios-shared/workspace"
        ));
        assert!(!sf.is_same_dir(
            &PathBuf::from(r"C:\dev\app"),
            "/Users/user/winios-shared/workspace"
        ));
    }

    #[test]
    fn build_ids() {
        let id = generate_build_id();
        assert!(is_valid_build_id(&id), "{id}");
        assert_eq!(id.len(), "20261128-101500-".len() + 8);
        assert_ne!(id, generate_build_id());
        assert!(!is_valid_build_id("a b"));
        assert!(!is_valid_build_id("../x"));
        assert!(!is_valid_build_id(""));
    }
}
