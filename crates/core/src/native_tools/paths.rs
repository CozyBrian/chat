//! Where a tool may look and write: inside the project's folders, by paths
//! relative to them, and never through a link that leads out.
use super::Workspace;
use std::path::{Component, Path, PathBuf};

/// One of a project's folders, as a tool names and reaches it.
#[derive(Clone, Debug, PartialEq)]
pub struct Root {
    /// What a call names it by: its folder's name, made unique.
    pub id: String,
    /// The folder itself, links resolved, fixed when the session opened.
    pub path: PathBuf,
}

/// The project's folders as roots, the main one first. `None` when the main
/// folder can't be found; an extra folder that can't is left out.
pub(super) fn roots(primary: &Path, extra: &[PathBuf]) -> Option<Vec<Root>> {
    let mut roots: Vec<Root> = Vec::new();
    for (i, folder) in std::iter::once(primary).chain(extra.iter().map(PathBuf::as_path)).enumerate() {
        let path = match std::fs::canonicalize(folder) {
            Ok(path) if path.is_dir() => path,
            _ if i == 0 => return None,
            _ => continue,
        };
        if roots.iter().any(|r| r.path == path) {
            continue;
        }
        let name: String = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "root".into())
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') { c } else { '-' })
            .collect();
        let mut id = name.clone();
        let mut n = 2;
        while roots.iter().any(|r| r.id == id) {
            id = format!("{name}-{n}");
            n += 1;
        }
        roots.push(Root { id, path });
    }
    Some(roots)
}

/// A place in the project a call named, checked.
#[derive(Clone, Debug)]
pub(super) struct Target {
    pub root: Root,
    /// The real path, inside the root.
    pub path: PathBuf,
    /// As the model named it, tidied: relative, with forward slashes.
    pub shown: String,
}

/// Files whose contents are secrets rather than source: credentials and
/// private keys. Tools don't read, search or write them, whoever asks and
/// whatever the rules say. Environment files aren't among them: whether a
/// `.env` is read is for the permission rules, which ask by default.
pub fn sensitive(relative: &Path) -> bool {
    let lower = |c: Component| c.as_os_str().to_string_lossy().to_lowercase();
    if relative.components().any(|c| matches!(lower(c).as_str(), ".ssh" | ".gnupg" | ".aws" | ".azure" | ".kube" | ".docker")) {
        return true;
    }
    let Some(name) = relative.file_name().map(|n| n.to_string_lossy().to_lowercase()) else { return false };
    if matches!(
        name.as_str(),
        ".netrc"
            | ".npmrc"
            | ".pypirc"
            | ".git-credentials"
            | ".htpasswd"
            | "id_rsa"
            | "id_dsa"
            | "id_ecdsa"
            | "id_ed25519"
            | "credentials.json"
            | "secrets.json"
    ) {
        return true;
    }
    let extension = Path::new(&name).extension().map(|e| e.to_string_lossy().into_owned()).unwrap_or_default();
    matches!(extension.as_str(), "pem" | "key" | "p12" | "pfx" | "keystore" | "jks" | "kdbx" | "ppk")
}

/// Git's own folder: read through the Git tools, never as files.
fn git_internal(relative: &Path) -> bool {
    relative.components().any(|c| c.as_os_str() == ".git")
}

impl Workspace {
    /// The root a call named, or the main one for `None`.
    pub(super) fn root(&self, id: Option<&str>) -> Result<&Root, String> {
        match id.map(str::trim).filter(|id| !id.is_empty()) {
            None => Ok(self.primary()),
            Some(id) => self.roots.iter().find(|r| r.id == id).ok_or_else(|| {
                let known: Vec<&str> = self.roots.iter().map(|r| r.id.as_str()).collect();
                format!("There is no project root `{id}`. The roots are: {}.", known.join(", "))
            }),
        }
    }

    /// The path as it is safe to follow, relative to its root, or why it isn't.
    fn relative(given: &str) -> Result<PathBuf, String> {
        let outside = || format!("`{given}` is outside the project. Paths are relative to a project root.");
        if given.contains('\0') {
            return Err("The path isn't a valid one.".into());
        }
        let path = Path::new(given.trim());
        if path.is_absolute() || given.trim_start().starts_with('~') {
            return Err(outside());
        }
        let mut relative = PathBuf::new();
        for part in path.components() {
            match part {
                Component::Normal(name) => relative.push(name),
                Component::CurDir => {}
                // Going up is refused outright rather than worked out: `a/../../b` has no business here.
                Component::ParentDir | Component::RootDir | Component::Prefix(_) => return Err(outside()),
            }
        }
        if git_internal(&relative) {
            return Err(format!("`{given}` is inside Git's own folder, which tools don't open. Use git_status and git_diff."));
        }
        if sensitive(&relative) {
            return Err(format!("`{given}` looks like it holds credentials or keys, so tools don't open it."));
        }
        Ok(relative)
    }

    fn shown(relative: &Path) -> String {
        let shown = relative.components().map(|c| c.as_os_str().to_string_lossy()).collect::<Vec<_>>().join("/");
        if shown.is_empty() { ".".into() } else { shown }
    }

    /// Something that is there: a file or a directory inside the root, once
    /// every link on the way has been followed.
    pub(super) fn existing(&self, root: Option<&str>, given: &str) -> Result<Target, String> {
        let root = self.root(root)?.clone();
        let relative = Self::relative(given)?;
        let shown = Self::shown(&relative);
        let missing = || format!("`{shown}` doesn't exist in the project.");
        let path = std::fs::canonicalize(root.path.join(&relative)).map_err(|_| missing())?;
        // A link may lead anywhere; what counts is where it ends up.
        let Ok(inside) = path.strip_prefix(&root.path) else {
            return Err(format!("`{shown}` leads outside the project, so tools don't follow it."));
        };
        if git_internal(inside) || sensitive(inside) {
            return Err(format!("`{shown}` leads to a file tools don't open."));
        }
        let kind = std::fs::metadata(&path).map_err(|_| missing())?.file_type();
        if !kind.is_file() && !kind.is_dir() {
            return Err(format!("`{shown}` is not a regular file or a directory."));
        }
        Ok(Target { root, path, shown })
    }

    /// Somewhere nothing is yet: the nearest folder that exists must be
    /// inside the root, and nothing, not even a dangling link, may be at the
    /// path itself.
    pub(super) fn vacant(&self, root: Option<&str>, given: &str) -> Result<Target, String> {
        let root = self.root(root)?.clone();
        let relative = Self::relative(given)?;
        let shown = Self::shown(&relative);
        if relative.as_os_str().is_empty() {
            return Err("The path names the project root, not a file.".into());
        }
        let wanted = root.path.join(&relative);
        if std::fs::symlink_metadata(&wanted).is_ok() {
            return Err(format!("`{shown}` already exists. Use edit_file to change it."));
        }
        let mut parent = wanted.parent().unwrap_or(&root.path).to_path_buf();
        let mut below = vec![wanted.file_name().unwrap_or_default().to_os_string()];
        while std::fs::symlink_metadata(&parent).is_err() {
            below.push(parent.file_name().unwrap_or_default().to_os_string());
            if !parent.pop() {
                break;
            }
        }
        let parent = std::fs::canonicalize(&parent).map_err(|_| format!("`{shown}` can't be created there."))?;
        if !parent.starts_with(&root.path) || !parent.is_dir() {
            return Err(format!("`{shown}` leads outside the project, so tools don't write there."));
        }
        let path = below.iter().rev().fold(parent, |path, part| path.join(part));
        Ok(Target { root, path, shown })
    }

    /// What a permission rule is matched against for `target`: its path
    /// from the main root, or the whole path under any other root. A name
    /// that reached it through a link is given too, so a rule about either
    /// applies.
    pub(super) fn resources(&self, target: &Target) -> Vec<String> {
        let real = self.resource(&target.root, &target.path);
        let named = self.resource(&target.root, &target.root.path.join(&target.shown));
        if named == real { vec![real] } else { vec![real, named] }
    }

    /// The same for any path under `root`, there or not.
    pub(super) fn resource(&self, root: &Root, path: &Path) -> String {
        if *root == self.roots[0] {
            return path.strip_prefix(&root.path).map(Self::shown).unwrap_or_else(|_| path.to_string_lossy().into_owned());
        }
        path.to_string_lossy().into_owned()
    }

    /// A path under one of the roots, as the model would name it.
    pub(super) fn name(&self, root: &Root, path: &Path) -> String {
        path.strip_prefix(&root.path).map(Self::shown).unwrap_or_else(|_| ".".into())
    }
}

#[cfg(test)]
mod tests {
    use super::super::testing::Project;
    use super::*;

    #[test]
    fn paths_stay_inside_the_project() {
        let project = Project::new("paths");
        project.write("src/lib.rs", "fn main() {}\n");
        project.write(".git/config", "[core]\n");
        project.write(".env", "TOKEN=abc\n");
        project.write(".env.example", "TOKEN=\n");
        let outside = Project::new("paths-outside");
        outside.write("secret.txt", "outside\n");
        let workspace = Workspace::open(&project.0, &[outside.0.clone(), outside.0.clone(), project.0.join("missing")]).unwrap();
        assert_eq!(workspace.roots.len(), 2, "a folder is a root once, and one that isn't there is none");
        let second = workspace.roots[1].id.clone();

        assert_eq!(workspace.existing(None, "src/lib.rs").unwrap().path, project.0.join("src/lib.rs"));
        assert_eq!(
            workspace.existing(None, "./src/../src/lib.rs").unwrap_err(),
            "`./src/../src/lib.rs` is outside the project. Paths are relative to a project root."
        );
        assert_eq!(workspace.existing(None, ".").unwrap().path, project.0);
        assert_eq!(workspace.existing(Some(&second), "secret.txt").unwrap().path, outside.0.join("secret.txt"));
        assert!(workspace.existing(Some("elsewhere"), "x").unwrap_err().contains("no project root"));
        for escape in ["../x", "/etc/passwd", "~/x", "src/../../x", "a/../../b"] {
            let refused = workspace.existing(None, escape).unwrap_err();
            assert!(refused.contains("outside the project"), "{escape}: {refused}");
            assert!(workspace.vacant(None, escape).is_err(), "{escape}");
        }
        // Git's folder and keys are closed to reads and writes alike, whatever the rules say.
        for closed in [".git/config", ".git", "keys/server.pem", ".ssh/known_hosts", "id_ed25519"] {
            assert!(workspace.existing(None, closed).is_err() && workspace.vacant(None, closed).is_err(), "{closed}");
        }
        // An environment file is a path like any other here: the permission rules say whether it is read.
        assert!(workspace.existing(None, ".env.example").is_ok() && workspace.existing(None, ".env").is_ok());
        assert_eq!(workspace.resources(&workspace.existing(None, ".env").unwrap()), [".env"]);
        assert_eq!(workspace.resources(&workspace.existing(None, "./src//lib.rs").unwrap()), ["src/lib.rs"]);
        // Under another root a rule sees the whole path, so one root's rules never read as another's.
        assert_eq!(workspace.resources(&workspace.existing(Some(&second), "secret.txt").unwrap()), [outside.0.join("secret.txt").to_string_lossy()]);
        // Errors name what was asked for, never where the project is.
        let home = project.0.to_string_lossy().into_owned();
        for refused in [workspace.existing(None, "nope.rs").unwrap_err(), workspace.existing(None, "../x").unwrap_err()] {
            assert!(!refused.contains(&home), "{refused}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_link_out_of_the_project_is_not_followed() {
        let project = Project::new("links");
        let outside = Project::new("links-outside");
        outside.write("secret.txt", "outside\n");
        project.write("real/inside.txt", "inside\n");
        std::os::unix::fs::symlink(outside.0.join("secret.txt"), project.0.join("leak.txt")).unwrap();
        std::os::unix::fs::symlink(&outside.0, project.0.join("away")).unwrap();
        std::os::unix::fs::symlink(project.0.join("real"), project.0.join("alias")).unwrap();
        std::os::unix::fs::symlink(outside.0.join("not-there"), project.0.join("dangling")).unwrap();
        std::os::unix::fs::symlink(project.0.join(".git"), project.0.join("history")).unwrap();
        project.write(".git/HEAD", "ref\n");
        let workspace = project.workspace();
        for leak in ["leak.txt", "away/secret.txt", "away"] {
            assert!(workspace.existing(None, leak).unwrap_err().contains("leads outside"), "{leak}");
        }
        assert!(workspace.existing(None, "history/HEAD").is_err());
        // A link that stays inside is where it points, and answers to rules about either name.
        assert_eq!(workspace.existing(None, "alias/inside.txt").unwrap().path, project.0.join("real/inside.txt"));
        assert_eq!(workspace.resources(&workspace.existing(None, "alias/inside.txt").unwrap()), ["real/inside.txt", "alias/inside.txt"]);
        // Nothing new is written through a link, or where one already is.
        assert!(workspace.vacant(None, "away/new.txt").unwrap_err().contains("leads outside"));
        assert!(workspace.vacant(None, "dangling").unwrap_err().contains("already exists"));
        assert_eq!(workspace.vacant(None, "alias/new.txt").unwrap().path, project.0.join("real/new.txt"));
        assert_eq!(workspace.vacant(None, "brand/new/file.txt").unwrap().path, project.0.join("brand/new/file.txt"));
        // A pipe is not a file to read.
        let pipe = std::ffi::CString::new(project.0.join("pipe").to_string_lossy().as_bytes()).unwrap();
        if unsafe { libc::mkfifo(pipe.as_ptr(), 0o600) } == 0 {
            assert!(workspace.existing(None, "pipe").unwrap_err().contains("not a regular file"));
        }
    }

    #[test]
    fn secrets_are_told_from_source() {
        for secret in ["id_rsa", "certs/tls.key", ".aws/config", "a/.ssh/config", ".npmrc", "store.kdbx", ".git-credentials"] {
            assert!(sensitive(Path::new(secret)), "{secret}");
        }
        // Environment files are left to the permission rules.
        for plain in [".env", ".env.local", "app/.envrc", ".env.example", "environment.rs", "src/keyboard.rs", "keys.md", "README.md", ".github/workflows/ci.yml", "monkey.rs"] {
            assert!(!sensitive(Path::new(plain)), "{plain}");
        }
    }
}
