//! Bounded, local application preferences, separate from custom themes.

use serde::{Deserialize, Serialize};
use std::{
    env,
    ffi::OsString,
    fmt,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

/// Maximum number of bytes read from a preferences file.
const MAX_BYTES: usize = 4096;

/// Sequence used with process ID and exclusive creation for sibling temporary files.
static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// Explicit settings selected in Flux. Missing fields leave theme and shell defaults intact.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Preferences {
    /// Built-in color palette index: Carbon (0), Violet (1), or Glacier (2).
    pub preset: Option<usize>,
    /// Override the theme's animation setting.
    pub motion: Option<bool>,
    /// Terminal font size in logical pixels, constrained to 10–22.
    pub font_size: Option<f32>,
    /// Preferred shell ID: `default`, `powershell`, `cmd`, or `bash`.
    pub shell: Option<String>,
}

impl Preferences {
    /// Read the local settings. A missing file or configuration directory means defaults.
    ///
    /// Returns an error for malformed or unsupported settings instead of silently replacing them.
    /// Example: a file containing `motion = false` overrides motion and leaves other values unset.
    pub fn load() -> Result<Self, String> {
        match settings_path() {
            Some(path) => Self::load_at(&path),
            None => Ok(Self::default()),
        }
    }

    /// Save this validated state to the local settings file without modifying `theme.toml`.
    ///
    /// For example, set `font_size` to `Some(15.0)` before calling this method.
    /// A temporary file in the same directory is synced and renamed over the previous
    /// file; write or rename failure leaves the previous file in place.
    pub fn save(&self) -> Result<(), String> {
        let path =
            settings_path().ok_or_else(|| "no configuration directory is available".to_string())?;
        self.save_at(&path)
    }

    /// Read and validate a preferences document at `path` without creating it.
    fn load_at(path: &Path) -> Result<Self, String> {
        check_filename(path)?;
        if !existing_regular_file(path)? {
            return Ok(Self::default());
        }
        let file = File::open(path).map_err(|err| file_error("open", path, err))?;
        if !file
            .metadata()
            .map_err(|err| file_error("inspect", path, err))?
            .is_file()
        {
            return Err(file_error("read", path, "expected a regular file"));
        }
        let mut bytes = Vec::new();
        file.take((MAX_BYTES + 1) as u64)
            .read_to_end(&mut bytes)
            .map_err(|err| file_error("read", path, err))?;
        if bytes.len() > MAX_BYTES {
            return Err(file_error("read", path, "preferences exceed 4096 bytes"));
        }
        let text = std::str::from_utf8(&bytes).map_err(|err| file_error("decode", path, err))?;
        let prefs: Self = toml::from_str(text).map_err(|err| file_error("parse", path, err))?;
        prefs.validate()?;
        Ok(prefs)
    }

    /// Atomically replace the preferences at `path`; never unlink its previous contents.
    fn save_at(&self, path: &Path) -> Result<(), String> {
        check_filename(path)?;
        self.validate()?;
        let data = toml::to_string(self).map_err(|err| file_error("serialize", path, err))?;
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        fs::create_dir_all(parent).map_err(|err| file_error("create directory", parent, err))?;
        existing_regular_file(path)?;
        let (temporary, mut file) = temporary_sibling(path, parent)?;
        let result = file
            .write_all(data.as_bytes())
            .and_then(|()| file.sync_all());
        // Windows cannot replace some paths while another handle is still open.
        drop(file);
        let result = result.and_then(|()| fs::rename(&temporary, path));
        if let Err(err) = result {
            let _ = fs::remove_file(&temporary);
            return Err(file_error("replace", path, err));
        }
        Ok(())
    }

    /// Reject unsupported palette, font, or shell values as one complete transaction.
    fn validate(&self) -> Result<(), String> {
        if self.preset.is_some_and(|value| value > 2) {
            return Err("preset must be Carbon (0), Violet (1), or Glacier (2)".into());
        }
        if self
            .font_size
            .is_some_and(|value| !(10.0..=22.0).contains(&value))
        {
            return Err("font_size must be between 10 and 22".into());
        }
        if self
            .shell
            .as_deref()
            .is_some_and(|shell| !matches!(shell, "default" | "powershell" | "cmd" | "bash"))
        {
            return Err("shell must be default, powershell, cmd, or bash".into());
        }
        Ok(())
    }
}

/// Resolve the settings path without creating a directory. An explicit override wins.
fn settings_path() -> Option<PathBuf> {
    let override_path = env::var_os("FLUX_TERMINAL_SETTINGS").filter(|value| !value.is_empty());
    if let Some(path) = override_path {
        return Some(PathBuf::from(path));
    }
    if cfg!(windows) {
        return env::var_os("APPDATA")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .map(|path| path.join("FluxTerminal").join("settings.toml"));
    }
    env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| {
            env::var_os("HOME")
                .map(PathBuf::from)
                .filter(|path| path.is_absolute())
                .map(|path| path.join(".config"))
        })
        .map(|path| path.join("flux-terminal").join("settings.toml"))
}

/// Allow a named TOML settings file, never a theme file or PowerShell profile.
fn check_filename(path: &Path) -> Result<(), String> {
    let is_toml = path
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("toml"));
    let is_theme = path
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.eq_ignore_ascii_case("theme.toml"));
    if !is_toml || is_theme {
        return Err(file_error(
            "select",
            path,
            "expected a settings TOML file distinct from theme.toml",
        ));
    }
    Ok(())
}

/// Return whether the destination exists; reject directories, special files, and symlinks.
fn existing_regular_file(path: &Path) -> Result<bool, String> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_file() => Ok(true),
        Ok(_) => Err(file_error(
            "inspect",
            path,
            "expected a regular, non-symlink file",
        )),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(file_error("inspect", path, err)),
    }
}

/// Create an exclusively owned file beside the destination. Existing files are not overwritten.
fn temporary_sibling(path: &Path, parent: &Path) -> Result<(PathBuf, File), String> {
    for _ in 0..64 {
        let sequence = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let mut name = OsString::from(".");
        name.push(
            path.file_name()
                .ok_or_else(|| "settings path has no file name".to_string())?,
        );
        name.push(format!(".{}.{}.tmp", std::process::id(), sequence));
        let temporary = parent.join(name);
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)
        {
            Ok(file) => return Ok((temporary, file)),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(file_error("create temporary file", &temporary, err)),
        }
    }
    Err(file_error(
        "create temporary file",
        path,
        "no unique name available",
    ))
}

/// Create a user-facing file error without discarding its operating-system detail.
fn file_error(action: &str, path: &Path, err: impl fmt::Display) -> String {
    format!("cannot {action} {}: {err}", path.display())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Own a unique disposable directory without changing process-wide environment variables.
    struct Fixture(PathBuf);

    impl Fixture {
        /// Create a directory using the existing unique sequence.
        fn new() -> Self {
            let dir = env::temp_dir().join(format!(
                "flux-preferences-{}-{}",
                std::process::id(),
                TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for Fixture {
        /// Remove only the fixture created by this test.
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// Missing settings use defaults; subsequent saves preserve profile and theme bytes.
    #[test]
    fn defaults_and_atomic_replacement() {
        let fixture = Fixture::new();
        let path = fixture.0.join("nested/settings.toml");
        assert_eq!(Preferences::load_at(&path).unwrap(), Preferences::default());
        let mut prefs = Preferences {
            preset: Some(2),
            motion: Some(false),
            font_size: Some(17.0),
            shell: Some("powershell".into()),
        };
        prefs.save_at(&path).unwrap();
        let theme = path.with_file_name("theme.toml");
        fs::write(&theme, "theme-only").unwrap();
        prefs.font_size = Some(20.5);
        prefs.save_at(&path).unwrap();
        assert_eq!(Preferences::load_at(&path).unwrap(), prefs);
        assert_eq!(fs::read_to_string(&theme).unwrap(), "theme-only");
        assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 2);
    }

    /// A bad edit cannot erase the last saved bytes.
    #[test]
    fn invalid_save_keeps_previous_state() {
        let fixture = Fixture::new();
        let path = fixture.0.join("settings.toml");
        let mut prefs = Preferences {
            preset: Some(1),
            ..Default::default()
        };
        prefs.save_at(&path).unwrap();
        let prior = fs::read(&path).unwrap();
        prefs.font_size = Some(f32::NAN);
        assert!(prefs.save_at(&path).is_err());
        assert_eq!(fs::read(&path).unwrap(), prior);
        assert!(
            prefs
                .save_at(&fixture.0.join("Microsoft.PowerShell_profile.ps1"))
                .is_err()
        );
        assert!(prefs.save_at(&fixture.0.join("THEME.TOML")).is_err());
    }

    /// Unknown keys, invalid UTF-8, bounds, and invalid values produce errors.
    #[test]
    fn rejects_bad_documents() {
        let fixture = Fixture::new();
        let path = fixture.0.join("settings.toml");
        for bytes in [
            &b"font_szie = 12"[..],
            b"preset = 3",
            b"font_size = 40",
            b"shell = 'anything'",
            &[0xff, 0xfe],
            &[b' '; MAX_BYTES + 1],
        ] {
            fs::write(&path, bytes).unwrap();
            assert!(Preferences::load_at(&path).is_err());
        }
    }
}
