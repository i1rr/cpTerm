use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::util::strip_unc_prefix;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PaneSide {
    Left,
    Right,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LastSshConfig {
    pub host: String,
    #[serde(default = "default_ssh_port")]
    pub port: u16,
    pub user: String,
    pub path: String,
}

/// Use the same storage paths across session, bookmark, theme and log files.
pub(crate) fn config_path(name: Option<&str>) -> Result<PathBuf, confy::ConfyError> {
    #[cfg(test)]
    {
        thread_local! { static DIR: tempfile::TempDir = tempfile::tempdir().unwrap(); }
        Ok(DIR.with(|d| {
            d.path()
                .join(format!("{}.toml", name.unwrap_or("default-config")))
        }))
    }
    #[cfg(not(test))]
    confy::get_configuration_file_path("cpt", name)
}

fn default_ssh_port() -> u16 {
    22
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionConfig {
    pub left_dir: PathBuf,
    pub right_dir: PathBuf,
    pub active_pane: PaneSide,
    #[serde(default = "default_theme_name")]
    pub theme_name: String,
    #[serde(default)]
    pub last_ssh: Option<LastSshConfig>,
}

fn default_theme_name() -> String {
    "default".to_string()
}

impl Default for SessionConfig {
    fn default() -> Self {
        let home = dirs_home();
        Self {
            left_dir: home.clone(),
            right_dir: home,
            active_pane: PaneSide::Left,
            theme_name: default_theme_name(),
            last_ssh: None,
        }
    }
}

fn dirs_home() -> PathBuf {
    std::env::var("USERPROFILE")
        .or_else(|_| std::env::var("HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("."))
}

impl SessionConfig {
    pub fn load() -> Self {
        // confy 1.x uses "default-config" as the file name when None is passed, producing
        // "default-config.toml". We now use an explicit name ("cpt") so the file is "cpt.toml".
        // Migrate transparently: if "cpt.toml" doesn't exist but the legacy "default-config.toml"
        // does, load from the legacy file and save under the new name.
        let named_path = config_path(Some("cpt")).ok();
        let legacy_path = config_path(None).ok(); // default-config.toml

        let named_exists = named_path.as_ref().is_some_and(|p| p.exists());
        let legacy_exists = legacy_path.as_ref().is_some_and(|p| p.exists());

        let needs_save = !named_exists && legacy_exists;
        let loaded = if needs_save {
            log::warn!("migrating session config from default-config.toml to cpt.toml");
            config_path(None).and_then(confy::load_path)
        } else {
            config_path(Some("cpt")).and_then(confy::load_path)
        };
        let mut config: Self = match loaded {
            Ok(config) => config,
            Err(e) => {
                log::warn!("Cannot read session configuration: {e}");
                return Self::default();
            }
        };

        config.left_dir = strip_unc_prefix(config.left_dir);
        config.right_dir = strip_unc_prefix(config.right_dir);

        if needs_save {
            config.save();
        }

        config
    }

    pub fn save(&self) {
        // Recheck on save as the file may have been edited during this session.
        let Ok(path) = config_path(Some("cpt")) else {
            return;
        };
        match path.try_exists() {
            Ok(true) if confy::load_path::<Self>(&path).is_err() => {
                log::warn!("Leaving unreadable session configuration unchanged");
                return;
            }
            Err(e) => {
                log::warn!("Cannot inspect session configuration: {e}");
                return;
            }
            _ => {}
        }

        if let Err(e) = confy::store_path(path, self) {
            log::warn!("failed to save session config: {}", e);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bad_session_is_never_replaced_by_defaults() {
        let path = config_path(Some("cpt")).unwrap();
        std::fs::write(&path, "invalid [").unwrap();
        SessionConfig::load().save();
        assert_eq!(std::fs::read_to_string(path).unwrap(), "invalid [");
    }
}
