//! A Cataly Web installed by npm or Bun. Its package is never fetched from a registry: each signed
//! release carries `cataly-web-<target>-<version>.tgz` (the scoped package
//! `@vntrevx/cataly-web-<target>`, see [`name`]), listed in its signed `SHA256SUMS`, and the owner
//! installs that file globally. The package holds the binary as its `cataly` command, the
//! extension and the browser assets side by side. A global install of the next verified file
//! through the same package manager replaces that folder in place, so its path stays valid across
//! versions: the user service runs the binary there, and OMP's extension link points at the
//! extension there. `cataly update` verifies the next release's package file and hands it, as a
//! local file, to the package manager that installed this one, found from the folder's place.
//!
//! ```text
//! npm  <prefix>/lib/node_modules/@vntrevx/cataly-web-<target>/{cataly, cataly.ts, public/}
//! Bun  <BUN_INSTALL>/install/global/node_modules/@vntrevx/cataly-web-<target>/...
//! ```

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::command::{KILL_GRACE, Output, Spec, run};
use super::install::{BINARY, EXTENSION};
use super::release::{PRODUCT, TARGET};

/// The npm scope of Cataly Web's packages. Only this project's own release files carry it; no
/// name is ever resolved through a registry.
pub(crate) const SCOPE: &str = "@vntrevx";
/// A package manager's install of a local file, bounded.
const INSTALL_TIMEOUT: Duration = Duration::from_mins(5);
const INSTALL_OUTPUT: u64 = 256 * 1024;
/// What a package manager needs from the owner's shell besides the variables every child gets:
/// its own settings and cache. No registry, proxy or certificate setting is passed: the install
/// reads one local file.
const MANAGER_ENV: [&str; 3] = ["XDG_CONFIG_HOME", "XDG_CACHE_HOME", "NPM_CONFIG_USERCONFIG"];

/// The package's folder name under the scope: `cataly-web-<target>`.
fn folder() -> String {
    format!("{PRODUCT}-{TARGET}")
}

/// The package name for this target, `@vntrevx/cataly-web-<target>`.
pub(crate) fn name() -> String {
    format!("{SCOPE}/{}", folder())
}

/// The package manager that installed Cataly Web, and where it installs globally.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Manager {
    /// npm, with its global prefix.
    Npm { prefix: PathBuf },
    /// Bun, with its install folder (`BUN_INSTALL`).
    Bun { home: PathBuf },
}

impl Manager {
    pub(crate) fn name(&self) -> &'static str {
        match self {
            Self::Npm { .. } => "npm",
            Self::Bun { .. } => "bun",
        }
    }

    /// The command the owner would type to install the package file `file` globally.
    pub(crate) fn install_hint(&self, file: &str) -> String {
        match self {
            Self::Npm { .. } => format!("npm install --global --offline {file}"),
            Self::Bun { .. } => format!("bun add --global {file}"),
        }
    }

    /// The command that removes the global install.
    pub(crate) fn remove_hint(&self) -> String {
        match self {
            Self::Npm { .. } => format!("npm uninstall --global {}", name()),
            Self::Bun { .. } => format!("bun remove --global {}", name()),
        }
    }

    /// The argument list and extra environment that install the local package file `file` into
    /// this same place: the executable found on PATH, else the one beside the install. npm runs
    /// offline and without lifecycle scripts; the package has no dependencies.
    fn install_command(&self, file: &Path) -> (Vec<String>, Vec<(&'static str, String)>) {
        let file = file.display().to_string();
        let executable = |name: &str, beside: PathBuf| {
            crate::omp::resolve(name)
                .unwrap_or(beside)
                .display()
                .to_string()
        };
        match self {
            Self::Npm { prefix } => (
                vec![
                    executable("npm", prefix.join("bin/npm")),
                    "install".into(),
                    "--global".into(),
                    "--prefix".into(),
                    prefix.display().to_string(),
                    "--offline".into(),
                    "--ignore-scripts".into(),
                    "--no-audit".into(),
                    "--no-fund".into(),
                    file,
                ],
                Vec::new(),
            ),
            Self::Bun { home } => (
                vec![
                    executable("bun", home.join("bin/bun")),
                    "add".into(),
                    "--global".into(),
                    "--ignore-scripts".into(),
                    file,
                ],
                vec![("BUN_INSTALL", home.display().to_string())],
            ),
        }
    }

    /// Installs the verified local package file `file` globally through this package manager.
    pub(crate) async fn install(&self, file: &Path) -> Result<(), String> {
        let (argv, own) = self.install_command(file);
        let mut values: Vec<(&str, String)> = MANAGER_ENV
            .iter()
            .filter_map(|k| std::env::var(k).ok().map(|v| (*k, v)))
            .collect();
        values.extend(own);
        let env: Vec<(&str, &str)> = values.iter().map(|(k, v)| (*k, v.as_str())).collect();
        let name = self.name();
        let done = run(&Spec {
            argv: &argv,
            cwd: None,
            env: &env,
            timeout: INSTALL_TIMEOUT,
            kill_grace: KILL_GRACE,
            output_cap: INSTALL_OUTPUT,
            output: Output::Capture,
        })
        .await
        .map_err(|e| format!("{name} did not run: {e}"))?;
        if done.timed_out {
            return Err(format!("{name} did not finish within 5 minutes"));
        }
        if done.success() {
            return Ok(());
        }
        let said = String::from_utf8_lossy(&done.stderr);
        let last = said
            .lines()
            .rev()
            .find(|l| !l.trim().is_empty())
            .unwrap_or("no message");
        Err(format!(
            "`{}` failed: {last}",
            self.install_hint(&file.display().to_string())
        ))
    }
}

/// Cataly Web as a package install: the package folder and, when its place says so, the package
/// manager that put it there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Package {
    /// `.../node_modules/@vntrevx/cataly-web-<target>`.
    pub(crate) dir: PathBuf,
    pub(crate) manager: Option<Manager>,
}

impl Package {
    /// The running binary's package, when it runs from one.
    pub(crate) fn of_running() -> Option<Self> {
        let exe = std::env::current_exe()
            .and_then(std::fs::canonicalize)
            .ok()?;
        Self::at(&exe)
    }

    /// The package `exe` belongs to, when it is
    /// `.../node_modules/@vntrevx/cataly-web-<target>/cataly`. The original Cataly's packages
    /// (`cataly-<target>`, unscoped) are not this product's.
    pub(crate) fn at(exe: &Path) -> Option<Self> {
        let dir = exe.parent()?;
        if exe.file_name()? != BINARY || dir.file_name()? != folder().as_str() {
            return None;
        }
        let scope = dir.parent().filter(|s| named(s, SCOPE))?;
        let modules = scope.parent().filter(|m| named(m, "node_modules"))?;
        Some(Self {
            dir: dir.to_path_buf(),
            manager: manager(modules),
        })
    }

    pub(crate) fn binary(&self) -> PathBuf {
        self.dir.join(BINARY)
    }

    pub(crate) fn extension(&self) -> PathBuf {
        self.dir.join(EXTENSION)
    }

    /// Points OMP's extension link at this package's extension: made when absent, replaced when
    /// it is a link into an earlier Cataly Web install (or one whose target is gone), left alone
    /// when it already holds this binary's bridge. A file, or a link into another program (the
    /// original Cataly among them), is refused.
    pub(crate) fn link_extension(&self) -> Result<(), String> {
        link_extension_at(&crate::omp::extension::link()?, &self.extension())
    }

    /// Removes OMP's extension link when it points at this package.
    pub(crate) fn unlink_extension(&self) -> Result<(), String> {
        let link = crate::omp::extension::link()?;
        if std::fs::read_link(&link).ok().as_deref() == Some(self.extension().as_path()) {
            std::fs::remove_file(&link).map_err(|e| format!("{}: {e}", link.display()))?;
        }
        Ok(())
    }
}

fn named(path: &Path, name: &str) -> bool {
    path.file_name() == Some(OsStr::new(name))
}

/// The package manager whose global layout holds `modules` (the `node_modules` folder above the
/// scope folder).
fn manager(modules: &Path) -> Option<Manager> {
    let up = modules.parent()?;
    if named(up, "global") {
        let install = up.parent().filter(|i| named(i, "install"))?;
        return Some(Manager::Bun {
            home: install.parent()?.to_path_buf(),
        });
    }
    let lib = Some(up).filter(|l| named(l, "lib"))?;
    Some(Manager::Npm {
        prefix: lib.parent()?.to_path_buf(),
    })
}

/// Whether `target` (an extension link's target) lies in a Cataly Web install: a component named
/// `cataly-web` (the program folder) or `cataly-web-<target>` (a package).
fn ours(target: &Path) -> bool {
    target.components().any(|c| {
        c.as_os_str()
            .to_str()
            .is_some_and(|c| c == PRODUCT || c == folder())
    })
}

fn link_extension_at(link: &Path, target: &Path) -> Result<(), String> {
    match std::fs::symlink_metadata(link) {
        Ok(meta) if !meta.file_type().is_symlink() => {
            return Err(format!(
                "{} exists and is not Cataly Web's link; move it away first",
                link.display()
            ));
        }
        Ok(_) if std::fs::read(link).ok() == std::fs::read(target).ok() => return Ok(()),
        Ok(_) => {
            let current = std::fs::read_link(link).map_err(|e| format!("{}: {e}", link.display()))?;
            if link.exists() && !ours(&current) {
                return Err(format!(
                    "{} links {}, which is not Cataly Web's (the original Cataly or another \
                     program owns it); move it away first",
                    link.display(),
                    current.display()
                ));
            }
        }
        Err(_) => {}
    }
    let dir = link.parent().ok_or("the extension link has no folder")?;
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let part = dir.join(format!(".{}.part", super::install::EXTENSION));
    let _ = std::fs::remove_file(&part);
    std::os::unix::fs::symlink(target, &part).map_err(|e| format!("{}: {e}", part.display()))?;
    std::fs::rename(&part, link).map_err(|e| format!("{}: {e}", link.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sys::fs::tests::scratch;

    fn exe(modules: &str) -> PathBuf {
        Path::new(modules)
            .join(SCOPE)
            .join(folder())
            .join(BINARY)
    }

    #[test]
    fn finds_the_package_and_its_manager_from_the_path() {
        let npm = Package::at(&exe("/usr/local/lib/node_modules")).unwrap();
        assert_eq!(
            npm.manager,
            Some(Manager::Npm {
                prefix: "/usr/local".into()
            })
        );
        assert_eq!(npm.binary(), exe("/usr/local/lib/node_modules"));
        let bun = Package::at(&exe("/home/u/.bun/install/global/node_modules")).unwrap();
        assert_eq!(
            bun.manager,
            Some(Manager::Bun {
                home: "/home/u/.bun".into()
            })
        );
        assert_eq!(bun.extension(), bun.dir.join(EXTENSION));
        let local = Package::at(&exe("/work/app/node_modules")).unwrap();
        assert_eq!(local.manager, None, "a project's own node_modules");

        for other in [
            PathBuf::from("/home/u/.local/share/cataly-web/versions/0.2.0/cataly"),
            // The original Cataly's package, hoisted or nested: never this product.
            Path::new("/usr/local/lib/node_modules")
                .join(format!("cataly-{TARGET}"))
                .join(BINARY),
            Path::new("/usr/local/lib/node_modules/cataly/node_modules")
                .join(format!("cataly-{TARGET}"))
                .join(BINARY),
            Path::new("/x/node_modules/@other").join(folder()).join(BINARY),
            Path::new("/x/node_modules").join(folder()).join(BINARY),
            Path::new("/x/node_modules")
                .join(SCOPE)
                .join(folder())
                .join("other"),
        ] {
            assert_eq!(Package::at(&other), None, "{}", other.display());
        }
    }

    #[test]
    fn installs_name_only_the_verified_local_file() {
        let npm = Manager::Npm {
            prefix: "/p".into(),
        };
        let (argv, env) = npm.install_command(Path::new("/r/cataly-web.tgz"));
        assert_eq!(
            argv.get(1..).unwrap(),
            [
                "install",
                "--global",
                "--prefix",
                "/p",
                "--offline",
                "--ignore-scripts",
                "--no-audit",
                "--no-fund",
                "/r/cataly-web.tgz"
            ]
        );
        assert_eq!(env, Vec::<(&str, String)>::new());
        let bun = Manager::Bun { home: "/b".into() };
        let (argv, env) = bun.install_command(Path::new("/r/cataly-web.tgz"));
        assert_eq!(
            argv.get(1..).unwrap(),
            ["add", "--global", "--ignore-scripts", "/r/cataly-web.tgz"]
        );
        assert_eq!(env, [("BUN_INSTALL", "/b".to_string())]);
        assert_eq!(
            bun.remove_hint(),
            format!("bun remove --global @vntrevx/cataly-web-{TARGET}")
        );
    }

    #[test]
    fn the_extension_link_follows_the_package_and_never_takes_anothers() {
        let dir = scratch("package-link");
        let link = dir.join("agent/extensions/cataly.ts");
        let ours = dir.join("cataly-web");
        std::fs::create_dir_all(&ours).unwrap();
        let (old, new) = (ours.join("old.ts"), ours.join("new.ts"));
        std::fs::write(&old, "old").unwrap();
        std::fs::write(&new, "new").unwrap();
        link_extension_at(&link, &old).unwrap();
        assert_eq!(std::fs::read_link(&link).unwrap(), old);
        link_extension_at(&link, &new).unwrap();
        assert_eq!(
            std::fs::read_link(&link).unwrap(),
            new,
            "an earlier Cataly Web link is replaced"
        );
        std::fs::write(&old, "new").unwrap();
        link_extension_at(&link, &old).unwrap();
        assert_eq!(
            std::fs::read_link(&link).unwrap(),
            new,
            "a link holding the same bridge stays"
        );

        // The original Cataly's live link stays, whatever bridge it holds; a dangling one goes.
        let original = dir.join("share/cataly/current/cataly.ts");
        std::fs::create_dir_all(original.parent().unwrap()).unwrap();
        std::fs::write(&original, "theirs").unwrap();
        std::fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink(&original, &link).unwrap();
        assert!(link_extension_at(&link, &new).unwrap_err().contains("original Cataly"));
        assert_eq!(std::fs::read_link(&link).unwrap(), original);
        std::fs::remove_file(&original).unwrap();
        link_extension_at(&link, &new).unwrap();
        assert_eq!(std::fs::read_link(&link).unwrap(), new, "a dangling link is replaced");

        std::fs::remove_file(&link).unwrap();
        std::fs::write(&link, "mine").unwrap();
        assert!(link_extension_at(&link, &new).is_err());
        assert_eq!(std::fs::read(&link).unwrap(), b"mine");
    }
}
