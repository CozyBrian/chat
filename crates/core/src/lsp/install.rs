//! Installing language servers on first use, into Chat's own folder, as Zed
//! does: nothing global is touched. npm servers go into a private prefix with
//! the user's own npm; rust-analyzer, marksman and lemminx are their release
//! binaries; gopls is built with `go install` into a private GOBIN. A server already on PATH is
//! always preferred over one installed here.
use super::{ServerSpec, registry};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    process::Command,
    sync::{Arc, LazyLock, Mutex},
};

/// How a default server is installed.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Installer {
    /// `packages` into a prefix named `dir`; the server is `bin` in its `.bin`.
    /// Several servers can share one package (JSON, CSS and HTML do).
    Npm { dir: &'static str, packages: &'static [&'static str], bin: &'static str },
    /// The release binary for this machine, packed as [`release_url`] says.
    Release { dir: &'static str, bin: &'static str },
    /// `go install module` with a private GOBIN.
    Go { dir: &'static str, module: &'static str, bin: &'static str },
}

impl Installer {
    fn dir(self) -> &'static str {
        match self {
            Self::Npm { dir, .. } | Self::Release { dir, .. } | Self::Go { dir, .. } => dir,
        }
    }

    /// Where the server's command ends up, under `root`. On Windows npm
    /// leaves a `.cmd` beside its shell script, and `go install` an `.exe`.
    fn bin_in(self, root: &Path) -> PathBuf {
        let dir = root.join(self.dir());
        let ext = |bin: &str, ext: &str| if cfg!(windows) { format!("{bin}.{ext}") } else { bin.to_string() };
        match self {
            Self::Npm { bin, .. } => dir.join("node_modules").join(".bin").join(ext(bin, "cmd")),
            Self::Release { bin, .. } => dir.join(ext(bin, "exe")),
            Self::Go { bin, .. } => dir.join("bin").join(ext(bin, "exe")),
        }
    }

    /// What has to be on PATH to install it.
    fn needs(self) -> (&'static str, &'static str) {
        match self {
            Self::Npm { .. } => ("npm", "Node.js (npm)"),
            Self::Release { .. } => ("curl", "curl"),
            Self::Go { .. } => ("go", "Go"),
        }
    }
}

/// The installer for a server, when it's one of the defaults run as they come:
/// a server set up with its own command in settings is the user's to install.
pub fn installer(spec: &ServerSpec) -> Option<Installer> {
    let default = ServerSpec::defaults().into_iter().find(|d| d.name == spec.name)?;
    if default.command != spec.command {
        return None;
    }
    let shared = |bin| Installer::Npm { dir: "vscode-langservers-extracted", packages: &["vscode-langservers-extracted"], bin };
    Some(match spec.name.as_str() {
        "typescript-language-server" => Installer::Npm {
            dir: "typescript-language-server",
            // TypeScript 7 is the native port, without the `tsserver` this
            // server drives; 6 is the last with it.
            packages: &["typescript-language-server", "typescript@6"],
            bin: "typescript-language-server",
        },
        "vscode-json-language-server" => shared("vscode-json-language-server"),
        "vscode-css-language-server" => shared("vscode-css-language-server"),
        "vscode-html-language-server" => shared("vscode-html-language-server"),
        "yaml-language-server" => Installer::Npm { dir: "yaml-language-server", packages: &["yaml-language-server"], bin: "yaml-language-server" },
        "pyright" => Installer::Npm { dir: "pyright", packages: &["pyright"], bin: "pyright-langserver" },
        "rust-analyzer" if release_url("rust-analyzer").is_some() => Installer::Release { dir: "rust-analyzer", bin: "rust-analyzer" },
        "gopls" => Installer::Go { dir: "gopls", module: "golang.org/x/tools/gopls@latest", bin: "gopls" },
        // HashiCorp's releases are versioned zips with no `latest` link; Go builds it as it does gopls.
        "terraform-ls" => Installer::Go { dir: "terraform-ls", module: "github.com/hashicorp/terraform-ls@latest", bin: "terraform-ls" },
        "prisma-language-server" => Installer::Npm { dir: "prisma-language-server", packages: &["@prisma/language-server"], bin: "prisma-language-server" },
        // Astro's server drives TypeScript's library, which TypeScript 7 no longer ships.
        "astro-ls" => Installer::Npm { dir: ASTRO, packages: &["@astrojs/language-server", "typescript@6"], bin: "astro-ls" },
        "marksman" if release_url("marksman").is_some() => Installer::Release { dir: "marksman", bin: "marksman" },
        "lemminx" if release_url("lemminx").is_some() => Installer::Release { dir: "lemminx", bin: "lemminx" },
        _ => return None,
    })
}

/// How a release binary comes packed.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Packed {
    Gzip,
    /// A zip holding the binary alone.
    Zip,
    Bare,
}

/// The latest release of a binary server for this machine, and how it's packed.
fn release_url(name: &str) -> Option<(String, Packed)> {
    let (arch, os) = (std::env::consts::ARCH, std::env::consts::OS);
    if !matches!(arch, "aarch64" | "x86_64") || !matches!(os, "macos" | "linux") {
        return None;
    }
    match name {
        "rust-analyzer" => {
            let target = if os == "macos" { "apple-darwin" } else { "unknown-linux-gnu" };
            Some((format!("https://github.com/rust-lang/rust-analyzer/releases/latest/download/rust-analyzer-{arch}-{target}.gz"), Packed::Gzip))
        }
        "marksman" => {
            // One universal binary for macOS.
            let file = match (os, arch) {
                ("macos", _) => "marksman-macos",
                (_, "aarch64") => "marksman-linux-arm64",
                _ => "marksman-linux-x64",
            };
            Some((format!("https://github.com/artempyanykh/marksman/releases/latest/download/{file}"), Packed::Bare))
        }
        "lemminx" => {
            let os = if os == "macos" { "osx" } else { "linux" };
            let arch = if arch == "aarch64" { "aarch_64" } else { "x86_64" };
            Some((format!("https://github.com/redhat-developer/vscode-xml/releases/latest/download/lemminx-{os}-{arch}.zip"), Packed::Zip))
        }
        _ => None,
    }
}

const TS: &str = "typescript-language-server";
const ASTRO: &str = "astro-ls";

/// The TypeScript a TypeScript server should use: the project's own (in its
/// `node_modules`, or one above it, as in a monorepo), so the editor matches the
/// build; else the one Chat installs beside the server.
pub fn tsdk(root: &Path) -> Option<PathBuf> {
    tsdk_beside(root, TS)
}

/// The TypeScript for a server that needs one: the project's, else the one
/// installed beside the server in its folder `dir`.
fn tsdk_beside(root: &Path, dir: &str) -> Option<PathBuf> {
    let lib = |dir: &Path| {
        let lib = dir.join("node_modules/typescript/lib");
        lib.join("tsserver.js").is_file().then_some(lib)
    };
    root.ancestors().find_map(lib).or_else(|| lib(&servers_dir()?.join(dir)))
}

/// The servers that can't start without a TypeScript to use.
fn needs_typescript(spec: &ServerSpec) -> Option<&'static str> {
    match spec.name.as_str() {
        TS => Some(TS),
        ASTRO => Some(ASTRO),
        _ => None,
    }
}

/// Whether the project brings its own TypeScript.
pub fn project_tsdk(root: &Path) -> bool {
    root.ancestors().any(|d| d.join("node_modules/typescript/lib/tsserver.js").is_file())
}

/// Whether a server needs installing before it can run at `root`: its command
/// is nowhere, or, for TypeScript, there's no TypeScript for it to use. A
/// TypeScript server installed on its own refuses to start without one.
pub fn needs_install(spec: &ServerSpec, root: &Path, path: Option<&str>) -> bool {
    locate(spec, path).is_none() || needs_typescript(spec).is_some_and(|dir| tsdk_beside(root, dir).is_none())
}

/// Options to start a server with, beyond its own: where TypeScript is, when
/// it's Chat's and not the project's.
pub fn options(spec: &ServerSpec, root: &Path) -> Option<serde_json::Value> {
    let mut options = spec.options.clone();
    if spec.name == TS && !project_tsdk(root) && let Some(lib) = tsdk(root) {
        let all = options.get_or_insert_with(|| serde_json::json!({}));
        if let Some(map) = all.as_object_mut() {
            map.insert("tsserver".into(), serde_json::json!({ "path": lib }));
        }
    }
    // Astro's server won't start without being told where TypeScript is,
    // the project's or its own. A path of the user's stays.
    if spec.name == ASTRO && let Some(lib) = tsdk_beside(root, ASTRO) {
        let all = options.get_or_insert_with(|| serde_json::json!({}));
        if let Some(ts) = all.as_object_mut().and_then(|m| m.entry("typescript").or_insert_with(|| serde_json::json!({})).as_object_mut()) {
            ts.entry("tsdk").or_insert_with(|| lib.to_string_lossy().into_owned().into());
        }
    }
    // rust-analyzer's symbol search finds only types unless told otherwise;
    // ⌘K's `#` wants functions and constants too. A setting of the user's stays.
    if spec.name == "rust-analyzer" {
        let all = options.get_or_insert_with(|| serde_json::json!({}));
        let search = ["workspace", "symbol", "search"]
            .iter()
            .try_fold(&mut *all, |at, key| at.as_object_mut().map(|m| m.entry(*key).or_insert_with(|| serde_json::json!({}))));
        if let Some(search) = search.and_then(serde_json::Value::as_object_mut) {
            search.entry("kind").or_insert_with(|| "all_symbols".into());
        }
        // It skips the workspace's own `target`, but walks a nested crate's
        // (an excluded member's, say): gigabytes, and until that walk is done
        // it knows no symbols at all. A list of the user's stays.
        let nested = nested_targets(root);
        if !nested.is_empty()
            && let Some(map) = all.as_object_mut()
            && let Some(files) = map.entry("files").or_insert_with(|| serde_json::json!({})).as_object_mut()
            && !files.contains_key("exclude")
            && !files.contains_key("excludeDirs")
        {
            files.insert("exclude".into(), nested.into());
        }
    }
    options
}

/// The build folders of the Cargo crates below `root`, but not its own, as
/// paths relative to it. Ignored folders aren't looked in, but a crate's
/// `target` is found by its `Cargo.toml`, ignored or not.
fn nested_targets(root: &Path) -> Vec<String> {
    // What's ignored (dependencies, output) is skipped, git or not. A crate's
    // build folder is too, ignored or not: it's what's being looked for.
    let walk = ignore::WalkBuilder::new(root)
        .max_depth(Some(5))
        .require_git(false)
        .filter_entry(|e| !(e.file_name() == "target" && e.path().parent().is_some_and(|p| p.join("Cargo.toml").is_file())))
        .build();
    let mut found: Vec<String> = walk
        .flatten()
        .filter(|e| e.file_name() == "Cargo.toml" && e.depth() > 1)
        .filter_map(|e| {
            let target = e.path().parent()?.join("target");
            // `/`-separated on every system, as settings files write paths.
            let relative = |p: &Path| p.components().map(|c| c.as_os_str().to_string_lossy()).collect::<Vec<_>>().join("/");
            target.is_dir().then(|| target.strip_prefix(root).ok().map(relative))?
        })
        .collect();
    found.sort();
    found
}

/// Chat's folder for the servers it installs.
pub fn servers_dir() -> Option<PathBuf> {
    Some(crate::settings::dir()?.join("servers"))
}

/// An npm package as `npm install` is given it: as pinned, or at its newest
/// when updating one that isn't pinned.
fn package_spec(package: &str, latest: bool) -> String {
    // A scope's `@` comes first; a version's after the name.
    let pinned = package.get(1..).is_some_and(|rest| rest.contains('@'));
    if latest && !pinned { format!("{package}@latest") } else { package.to_string() }
}

fn dir_has_typescript(root: &Path, dir: &str) -> bool {
    root.join(dir).join("node_modules/typescript/lib/tsserver.js").is_file()
}

fn runnable(path: &Path) -> bool {
    registry::runnable(path)
}

/// The command a server Chat installed runs as, if it's there.
pub fn installed(spec: &ServerSpec) -> Option<PathBuf> {
    let bin = installer(spec)?.bin_in(&servers_dir()?);
    runnable(&bin).then_some(bin)
}

/// Where to run a server from: its command on PATH, else Chat's own install.
pub fn locate(spec: &ServerSpec, path: Option<&str>) -> Option<PathBuf> {
    registry::which(&spec.command, path).filter(|p| !registry::proxy_missing(p)).or_else(|| installed(spec))
}

/// Whether the server runs from Chat's own install, which it can update.
pub fn managed(spec: &ServerSpec, path: Option<&str>) -> bool {
    registry::which(&spec.command, path).filter(|p| !registry::proxy_missing(p)).is_none() && installed(spec).is_some()
}

/// Why a server can't be installed here, if it can't.
pub fn missing(spec: &ServerSpec, path: Option<&str>) -> Option<String> {
    let Some(how) = installer(spec) else {
        return Some(format!("`{}` isn't on your PATH.", spec.command));
    };
    let (tool, what) = how.needs();
    registry::which(tool, path).is_none().then(|| format!("Installing it needs {what}, which isn't on your PATH."))
}

/// One install at a time per folder: JSON, CSS and HTML share theirs.
fn lock(dir: &str) -> Arc<Mutex<()>> {
    static LOCKS: LazyLock<Mutex<HashMap<String, Arc<Mutex<()>>>>> = LazyLock::new(Mutex::default);
    LOCKS.lock().unwrap().entry(dir.to_string()).or_default().clone()
}

/// What an install printed, and whether it worked.
pub struct Outcome {
    pub result: Result<PathBuf, String>,
    pub output: Vec<String>,
}

/// Install a server, or with `latest` install it again at its newest. Blocks
/// until done: run it off the UI thread.
pub fn install(spec: &ServerSpec, path: Option<&str>, latest: bool) -> Outcome {
    let mut output = Vec::new();
    let result = (|| {
        let how = installer(spec).ok_or_else(|| format!("{} can't be installed by Chat", spec.name))?;
        if let Some(why) = missing(spec, path) {
            return Err(why);
        }
        let root = servers_dir().ok_or("there's no folder to install into")?;
        let guard = lock(how.dir());
        let _held = guard.lock().unwrap();
        let bin = how.bin_in(&root);
        // Another server sharing the package may have just installed it. A
        // TypeScript server is only whole with TypeScript beside it.
        let whole = runnable(&bin) && needs_typescript(spec).is_none_or(|dir| dir_has_typescript(&root, dir));
        if !latest && whole {
            output.push(format!("already installed at {}", bin.display()));
            return Ok(bin);
        }
        let dir = root.join(how.dir());
        std::fs::create_dir_all(&dir).map_err(|e| format!("can't create {}: {e}", dir.display()))?;
        let mut cmd = match how {
            Installer::Npm { packages, .. } => {
                let mut cmd = Command::new(registry::which("npm", path).ok_or("npm isn't on PATH")?);
                cmd.args(["install", "--no-audit", "--no-fund", "--no-save", "--loglevel=error", "--prefix"]).arg(&dir);
                cmd.args(packages.iter().map(|p| package_spec(p, latest)));
                cmd
            }
            Installer::Release { bin: name, .. } => {
                let (url, packed) = release_url(name).ok_or("no release for this machine")?;
                // Downloaded whole, then moved into place, so a broken download
                // never leaves a half-written server behind.
                let fetch = match packed {
                    Packed::Gzip => r#"curl -fsSL --retry 2 "$1" | gunzip > "$2.part""#,
                    Packed::Bare => r#"curl -fsSL --retry 2 -o "$2.part" "$1""#,
                    Packed::Zip => r#"curl -fsSL --retry 2 -o "$2.zip" "$1" && unzip -p "$2.zip" > "$2.part"; ok=$?; rm -f "$2.zip"; [ $ok -eq 0 ]"#,
                };
                let script = format!(r#"{fetch} && chmod 755 "$2.part" && mv -f "$2.part" "$2""#);
                let mut cmd = Command::new("/bin/sh");
                cmd.args(["-c", &script, "sh", &url]).arg(&bin);
                output.push(format!("downloading {url}"));
                cmd
            }
            Installer::Go { module, .. } => {
                let mut cmd = Command::new(registry::which("go", path).ok_or("go isn't on PATH")?);
                cmd.args(["install", module]).env("GOBIN", dir.join("bin"));
                cmd
            }
        };
        if let Some(path) = path {
            cmd.env("PATH", path);
        }
        output.push(format!("installing {} into {}", spec.name, dir.display()));
        let ran = cmd.current_dir(&dir).output().map_err(|e| format!("couldn't run the installer: {e}"))?;
        output.extend(String::from_utf8_lossy(&ran.stdout).lines().chain(String::from_utf8_lossy(&ran.stderr).lines()).map(str::to_string));
        if !ran.status.success() {
            let last = output.iter().rev().find(|l| !l.trim().is_empty()).cloned().unwrap_or_default();
            return Err(format!("the install failed: {last}"));
        }
        // Checked as it will be used, so a package that installs but can't
        // serve (a TypeScript without `tsserver`) fails here, once, rather
        // than being installed again and again.
        if let Some(dir) = needs_typescript(spec) && !dir_has_typescript(&root, dir) {
            return Err("TypeScript installed, but without the tsserver this server needs".into());
        }
        if !runnable(&bin) {
            return Err(format!("the install finished, but {} isn't there", bin.display()));
        }
        output.push(format!("installed {}", bin.display()));
        Ok(bin)
    })();
    Outcome { result, output }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(name: &str) -> ServerSpec {
        ServerSpec::defaults().into_iter().find(|s| s.name == name).unwrap()
    }

    #[test]
    fn knows_how_to_install_the_common_servers() {
        assert!(matches!(installer(&spec("typescript-language-server")), Some(Installer::Npm { packages, .. }) if packages.contains(&"typescript@6")));
        // JSON, CSS and HTML share one package and one folder.
        let dirs: Vec<_> = ["vscode-json-language-server", "vscode-css-language-server", "vscode-html-language-server"]
            .iter()
            .map(|n| installer(&spec(n)).unwrap().dir())
            .collect();
        assert!(dirs.iter().all(|d| *d == "vscode-langservers-extracted"));
        assert!(matches!(installer(&spec("gopls")), Some(Installer::Go { .. })));
        assert!(installer(&spec("clangd")).is_none());
        assert!(installer(&spec("sourcekit-lsp")).is_none());
        assert!(matches!(installer(&spec("terraform-ls")), Some(Installer::Go { .. })));
        assert!(matches!(installer(&spec("prisma-language-server")), Some(Installer::Npm { .. })));
        assert!(matches!(installer(&spec("astro-ls")), Some(Installer::Npm { packages, .. }) if packages.contains(&"typescript@6")));
        // Release binaries are for macOS and Linux; on Windows these come from PATH.
        if cfg!(not(windows)) {
            assert!(matches!(installer(&spec("marksman")), Some(Installer::Release { .. })));
            assert!(matches!(installer(&spec("lemminx")), Some(Installer::Release { .. })));
        }
        // A server pointed at another command is the user's own.
        let mut own = spec("typescript-language-server");
        own.command = "/opt/tsls".into();
        assert!(installer(&own).is_none());
    }

    #[cfg(not(windows))]
    #[test]
    fn puts_commands_where_installers_leave_them() {
        let root = Path::new("/x");
        assert_eq!(
            installer(&spec("vscode-css-language-server")).unwrap().bin_in(root),
            Path::new("/x/vscode-langservers-extracted/node_modules/.bin/vscode-css-language-server")
        );
        assert_eq!(installer(&spec("gopls")).unwrap().bin_in(root), Path::new("/x/gopls/bin/gopls"));
        assert_eq!(installer(&spec("astro-ls")).unwrap().bin_in(root), Path::new("/x/astro-ls/node_modules/.bin/astro-ls"));
        assert_eq!(installer(&spec("lemminx")).unwrap().bin_in(root), Path::new("/x/lemminx/lemminx"));
    }

    #[cfg(windows)]
    #[test]
    fn puts_commands_where_installers_leave_them() {
        let root = Path::new(r"C:\x");
        assert_eq!(
            installer(&spec("vscode-css-language-server")).unwrap().bin_in(root),
            Path::new(r"C:\x\vscode-langservers-extracted\node_modules\.bin\vscode-css-language-server.cmd")
        );
        assert_eq!(installer(&spec("gopls")).unwrap().bin_in(root), Path::new(r"C:\x\gopls\bin\gopls.exe"));
    }

    #[test]
    fn keeps_pins_when_updating() {
        assert_eq!(package_spec("typescript@6", true), "typescript@6");
        assert_eq!(package_spec("typescript-language-server", true), "typescript-language-server@latest");
        assert_eq!(package_spec("@vue/language-server", true), "@vue/language-server@latest");
        assert_eq!(package_spec("@vue/language-server@2", true), "@vue/language-server@2");
        assert_eq!(package_spec("pyright", false), "pyright");
    }

    #[test]
    fn prefers_the_projects_own_typescript() {
        let base = std::env::temp_dir().join(format!("chat-tsdk-{}", std::process::id()));
        let app = base.join("packages/app");
        std::fs::create_dir_all(&app).unwrap();
        // Nothing yet: no TypeScript of the project's, nor (in this folder) Chat's.
        assert!(!project_tsdk(&app));
        // Hoisted to the monorepo's root.
        let lib = base.join("node_modules/typescript/lib");
        std::fs::create_dir_all(&lib).unwrap();
        std::fs::write(lib.join("tsserver.js"), "").unwrap();
        assert!(project_tsdk(&app));
        assert_eq!(tsdk(&app), Some(lib));
        // With its own, the server is left to find it: no path is forced on it.
        let ts = spec(TS);
        assert!(options(&ts, &app).is_none());
        // Astro's server is always told, as it can't find it itself.
        let astro = options(&spec(ASTRO), &app).unwrap();
        assert_eq!(astro["typescript"]["tsdk"], base.join("node_modules/typescript/lib").to_string_lossy().as_ref());
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn says_what_an_install_needs() {
        let ts = spec("typescript-language-server");
        let why = missing(&ts, Some("/nonexistent")).unwrap();
        assert!(why.contains("Node.js"), "{why}");
        assert!(missing(&spec("clangd"), Some("/nonexistent")).unwrap().contains("isn't on your PATH"));
    }
}

#[cfg(test)]
mod symbol_option_tests {
    use super::*;

    #[test]
    fn rust_analyzer_searches_every_kind_of_symbol() {
        let ra = ServerSpec::defaults().into_iter().find(|s| s.name == "rust-analyzer").unwrap();
        let given = options(&ra, Path::new("/tmp")).unwrap();
        assert_eq!(given["workspace"]["symbol"]["search"]["kind"], "all_symbols");
        // The user's own choice, and their other options, are kept.
        let mut mine = ra.clone();
        mine.options = Some(serde_json::json!({
            "cargo": { "features": "all" },
            "workspace": { "symbol": { "search": { "kind": "only_types", "limit": 50 } } },
        }));
        let given = options(&mine, Path::new("/tmp")).unwrap();
        assert_eq!(given["workspace"]["symbol"]["search"], serde_json::json!({ "kind": "only_types", "limit": 50 }));
        assert_eq!(given["cargo"]["features"], "all");
    }

    #[test]
    fn rust_analyzer_skips_nested_crates_build_folders() {
        let root = std::env::temp_dir().join(format!("chat-nested-targets-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for dir in ["target", "src", "mobile/bridge/target/debug", "mobile/bridge/src", "crates/a/src"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        for toml in ["Cargo.toml", "mobile/bridge/Cargo.toml", "crates/a/Cargo.toml"] {
            std::fs::write(root.join(toml), "").unwrap();
        }
        // Ignored, as such folders usually are: still found by its crate.
        std::fs::write(root.join(".gitignore"), "/target/\nmobile/bridge/target/\n").unwrap();
        let ra = ServerSpec::defaults().into_iter().find(|s| s.name == "rust-analyzer").unwrap();
        let given = options(&ra, &root).unwrap();
        assert_eq!(given["files"]["exclude"], serde_json::json!(["mobile/bridge/target"]));
        // The user's own list is theirs.
        let mut mine = ra.clone();
        mine.options = Some(serde_json::json!({ "files": { "exclude": ["vendor"] } }));
        assert_eq!(options(&mine, &root).unwrap()["files"]["exclude"], serde_json::json!(["vendor"]));
        std::fs::remove_dir_all(&root).ok();
    }
}
