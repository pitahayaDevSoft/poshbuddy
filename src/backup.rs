//! Automatic backup system for PowerShell configuration files
//!
//! This module provides:
//! - Automatic creation of backups before modifications
//! - Restoration of previous versions
//! - Backup limit per file (prevents infinite accumulation)
//! - Backup metadata (timestamp, reason, status)

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Information about a specific backup
#[derive(Debug, Clone)]
pub struct BackupInfo {
    pub path: PathBuf,
    pub timestamp: u64,
    #[allow(dead_code)]
    pub size_bytes: u64,
    #[allow(dead_code)]
    pub description: String,
}

/// Backup manager for PowerShell profiles
#[derive(Clone)]
pub struct BackupManager {
    backup_dir: PathBuf,
    max_backups_per_file: usize,
}

/// Errors that can occur during backup operations
#[derive(Debug)]
pub enum BackupError {
    Io(io::Error),
    ProfileNotFound(PathBuf),
    BackupNotFound(PathBuf),
    #[allow(dead_code)]
    InvalidBackupName(String),
    RestoreFailed {
        backup: PathBuf,
        target: PathBuf,
        source: io::Error,
    },
}

impl std::fmt::Display for BackupError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BackupError::Io(e) => write!(f, "I/O error: {}", e),
            BackupError::ProfileNotFound(p) => write!(f, "Profile not found: {}", p.display()),
            BackupError::BackupNotFound(b) => write!(f, "Backup not found: {}", b.display()),
            BackupError::InvalidBackupName(n) => write!(f, "Invalid backup name: {}", n),
            BackupError::RestoreFailed {
                backup,
                target,
                source,
            } => {
                write!(
                    f,
                    "Failed to restore {} to {}: {}",
                    backup.display(),
                    target.display(),
                    source
                )
            }
        }
    }
}

impl std::error::Error for BackupError {}

impl From<io::Error> for BackupError {
    fn from(err: io::Error) -> Self {
        BackupError::Io(err)
    }
}

impl BackupManager {
    /// Creates a new backup manager
    ///
    /// # Arguments
    /// * `max_backups_per_file` - Maximum number of backups to keep per file (default: 5)
    pub fn new(max_backups_per_file: Option<usize>) -> Self {
        let backup_dir = dirs::home_dir()
            .map(|h| h.join(".poshbuddy").join("backups"))
            .unwrap_or_else(|| PathBuf::from(".poshbuddy/backups"));

        Self {
            backup_dir,
            max_backups_per_file: max_backups_per_file.unwrap_or(5),
        }
    }

    #[cfg(test)]
    pub fn with_dir(backup_dir: PathBuf, max_backups_per_file: usize) -> Self {
        Self {
            backup_dir,
            max_backups_per_file,
        }
    }

    /// Creates the backup directory if it doesn't exist
    fn ensure_backup_dir(&self) -> Result<(), BackupError> {
        if !self.backup_dir.exists() {
            fs::create_dir_all(&self.backup_dir)?;
        }
        Ok(())
    }

    /// Generates a unique backup name based on timestamp, avoiding same-millisecond collisions.
    fn generate_backup_name(&self, original_path: &Path) -> PathBuf {
        let mut timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;

        let filename = original_path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("unknown");

        let extension = original_path
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or("ps1");

        loop {
            let backup_name = format!("{}_{}.backup.{}", filename, timestamp, extension);
            let candidate = self.backup_dir.join(backup_name);
            if !candidate.exists() {
                return candidate;
            }
            timestamp = timestamp.saturating_add(1);
        }
    }

    /// Creates a backup of the specified profile
    ///
    /// # Arguments
    /// * `profile_path` - Path to the PowerShell profile file
    /// * `description` - Change description (e.g., "Apply joker theme", "Install zoxide plugin")
    ///
    /// # Returns
    /// Path to the created backup file
    pub fn backup_profile(
        &self,
        profile_path: &Path,
        description: &str,
    ) -> Result<PathBuf, BackupError> {
        // Verify that the profile exists
        if !profile_path.exists() {
            return Err(BackupError::ProfileNotFound(profile_path.to_path_buf()));
        }

        self.ensure_backup_dir()?;

        let backup_path = self.generate_backup_name(profile_path);
        let content = fs::read(profile_path)?;
        fs::write(&backup_path, content)?;

        // Save metadata in .meta file
        let meta_path = backup_path.with_extension("meta");
        let meta_content = format!(
            "original_path={}\ndescription={}\ntimestamp={}",
            profile_path.display(),
            description,
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as u64
        );
        fs::write(meta_path, meta_content)?;

        // Clean up old backups if limit is exceeded
        self.cleanup_old_backups(profile_path)?;

        Ok(backup_path)
    }

    /// Lists all available backups for a specific profile
    /// Ordered from most recent to oldest
    pub fn list_backups(&self, profile_path: &Path) -> Result<Vec<BackupInfo>, BackupError> {
        self.ensure_backup_dir()?;

        let profile_name = profile_path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("unknown");

        let expected_ext = profile_path
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or("ps1");

        let mut backups = Vec::new();
        let search_prefix = format!("{}_", profile_name);

        for entry in fs::read_dir(&self.backup_dir)? {
            let entry = entry?;
            let path = entry.path();

            let Some(ext) = path.extension().and_then(|s| s.to_str()) else {
                continue;
            };

            // Exclude metadata sidecars and restrict to matching backup extensions
            if ext == "meta" || (ext != expected_ext && ext != "backup" && ext != "ps1") {
                continue;
            }

            if let Some(filename) = path.file_stem().and_then(|s| s.to_str()) {
                // Match `<profile_name>_<timestamp>.backup`
                if let Some(rest) = filename.strip_prefix(&search_prefix)
                    && let Some(ts_str) = rest.strip_suffix(".backup")
                    && let Ok(timestamp) = ts_str.parse::<u64>()
                {
                    let metadata = entry.metadata()?;
                    let size_bytes = metadata.len();

                    // Read description from meta file
                    let meta_path = path.with_extension("meta");
                    let description = fs::read_to_string(&meta_path)
                        .ok()
                        .and_then(|content| {
                            content
                                .lines()
                                .find_map(|l| l.strip_prefix("description="))
                                .map(str::to_string)
                        })
                        .unwrap_or_else(|| "No description".to_string());

                    backups.push(BackupInfo {
                        path,
                        timestamp,
                        size_bytes,
                        description,
                    });
                }
            }
        }

        // Sort by descending timestamp (most recent first)
        backups.sort_by_key(|b| std::cmp::Reverse(b.timestamp));

        Ok(backups)
    }

    /// Restores the most recent backup for a profile
    ///
    /// # Arguments
    /// * `profile_path` - Path to the profile to restore
    ///
    /// # Returns
    /// Information about the restored backup
    pub fn restore_latest(&self, profile_path: &Path) -> Result<BackupInfo, BackupError> {
        let backups = self.list_backups(profile_path)?;

        if let Some(latest) = backups.first() {
            self.restore_backup(&latest.path, profile_path)?;
            Ok(latest.clone())
        } else {
            let profile_name = profile_path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("unknown");
            let expected_ext = profile_path
                .extension()
                .and_then(|s| s.to_str())
                .unwrap_or("ps1");
            Err(BackupError::BackupNotFound(self.backup_dir.join(format!(
                "{}_*.backup.{}",
                profile_name, expected_ext
            ))))
        }
    }

    /// Restores a specific backup
    ///
    /// # Arguments
    /// * `backup_path` - Path to the backup file
    /// * `target_path` - Target path for the restoration
    pub fn restore_backup(
        &self,
        backup_path: &Path,
        target_path: &Path,
    ) -> Result<(), BackupError> {
        if !backup_path.exists() {
            return Err(BackupError::BackupNotFound(backup_path.to_path_buf()));
        }

        // Read the backup first so a unreadable backup never triggers side-effect writes
        let backup_content = fs::read(backup_path).map_err(|e| BackupError::RestoreFailed {
            backup: backup_path.to_path_buf(),
            target: target_path.to_path_buf(),
            source: e,
        })?;

        // Backup the current state before restoring
        if target_path.exists() {
            self.ensure_backup_dir()?;
            let pre_restore_backup = self.generate_backup_name(target_path);
            let current_content = fs::read(target_path)?;
            fs::write(&pre_restore_backup, current_content)?;

            let meta_path = pre_restore_backup.with_extension("meta");
            let meta_content = format!(
                "original_path={}\ndescription=Pre-restore safety backup\ntimestamp={}",
                target_path.display(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis() as u64
            );
            fs::write(meta_path, meta_content)?;
        }

        // Perform the restoration
        fs::write(target_path, backup_content).map_err(|e| BackupError::RestoreFailed {
            backup: backup_path.to_path_buf(),
            target: target_path.to_path_buf(),
            source: e,
        })?;

        Ok(())
    }

    /// Deletes old backups keeping only the N most recent ones
    fn cleanup_old_backups(&self, profile_path: &Path) -> Result<(), BackupError> {
        let backups = self.list_backups(profile_path)?;

        // If we have more backups than the limit, delete the oldest ones
        if backups.len() > self.max_backups_per_file {
            let to_remove = &backups[self.max_backups_per_file..];
            for backup in to_remove {
                let _ = fs::remove_file(&backup.path);
                let _ = fs::remove_file(backup.path.with_extension("meta"));
            }
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use tempfile::TempDir;

    fn create_test_backup_manager() -> (BackupManager, TempDir) {
        let temp_dir = TempDir::new().unwrap();
        let backup_dir = temp_dir.path().join("backups");

        let manager = BackupManager {
            backup_dir,
            max_backups_per_file: 3,
        };

        (manager, temp_dir)
    }

    fn create_test_profile(dir: &Path, name: &str, content: &str) -> PathBuf {
        let path = dir.join(name);
        let mut file = fs::File::create(&path).unwrap();
        file.write_all(content.as_bytes()).unwrap();
        path
    }

    #[test]
    fn test_backup_and_restore() {
        let (manager, temp_dir) = create_test_backup_manager();
        let profile = create_test_profile(temp_dir.path(), "test_profile.ps1", "original content");

        // Create backup
        let backup_path = manager.backup_profile(&profile, "Test backup").unwrap();
        assert!(backup_path.exists());

        // Wait a tiny bit so the prerestore backup gets a strictly greater timestamp than the actual backup
        std::thread::sleep(std::time::Duration::from_millis(10));

        // Modify the original file
        fs::write(&profile, "modified content").unwrap();

        // Restore backup
        manager.restore_latest(&profile).unwrap();

        // Verify it was restored
        let restored_content = fs::read_to_string(&profile).unwrap();
        assert_eq!(restored_content, "original content");
    }

    #[test]
    fn test_list_backups_order() {
        let (manager, temp_dir) = create_test_backup_manager();
        let profile = create_test_profile(temp_dir.path(), "test_profile.ps1", "v1");

        // Create multiple backups
        manager.backup_profile(&profile, "Backup 1").unwrap();
        std::thread::sleep(std::time::Duration::from_millis(10));

        fs::write(&profile, "v2").unwrap();
        manager.backup_profile(&profile, "Backup 2").unwrap();
        std::thread::sleep(std::time::Duration::from_millis(10));

        fs::write(&profile, "v3").unwrap();
        manager.backup_profile(&profile, "Backup 3").unwrap();

        // List backups
        let backups = manager.list_backups(&profile).unwrap();
        assert_eq!(backups.len(), 3);

        // Verify order (most recent first)
        assert!(backups[0].timestamp > backups[1].timestamp);
        assert!(backups[1].timestamp > backups[2].timestamp);

        // Verify descriptions
        assert_eq!(backups[0].description, "Backup 3");
        assert_eq!(backups[1].description, "Backup 2");
        assert_eq!(backups[2].description, "Backup 1");
    }

    #[test]
    fn test_cleanup_old_backups() {
        let (manager, temp_dir) = create_test_backup_manager();
        let profile = create_test_profile(temp_dir.path(), "test_profile.ps1", "v1");

        // Create 5 backups (max is 3)
        for i in 1..=5 {
            fs::write(&profile, format!("v{}", i)).unwrap();
            manager
                .backup_profile(&profile, &format!("Backup {}", i))
                .unwrap();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }

        // Only 3 should remain
        let backups = manager.list_backups(&profile).unwrap();
        assert_eq!(backups.len(), 3);

        // The most recent ones must remain
        assert_eq!(backups[0].description, "Backup 5");
        assert_eq!(backups[1].description, "Backup 4");
        assert_eq!(backups[2].description, "Backup 3");
    }

    #[test]
    fn test_restore_nonexistent_backup() {
        let (manager, _temp_dir) = create_test_backup_manager();
        let fake_backup = PathBuf::from("/nonexistent/backup.backup.ps1");
        let fake_target = PathBuf::from("/nonexistent/profile.ps1");

        let result = manager.restore_backup(&fake_backup, &fake_target);
        assert!(matches!(result, Err(BackupError::BackupNotFound(_))));
    }

    #[test]
    fn test_backup_nonexistent_profile() {
        let (manager, _temp_dir) = create_test_backup_manager();
        let fake_profile = PathBuf::from("/nonexistent/profile.ps1");

        let result = manager.backup_profile(&fake_profile, "Test");
        assert!(matches!(result, Err(BackupError::ProfileNotFound(_))));
    }

    #[test]
    fn test_restore_latest_empty() {
        let (manager, _temp_dir) = create_test_backup_manager();
        let fake_profile = PathBuf::from("profile.ps1");

        let result = manager.restore_latest(&fake_profile);
        assert!(matches!(result, Err(BackupError::BackupNotFound(_))));
    }

    #[test]
    fn test_backup_list_cleanup_and_restore_fish_profile() {
        let (manager, temp_dir) = create_test_backup_manager();
        let profile = create_test_profile(temp_dir.path(), "config.fish", "set -g fish_greeting");

        for i in 1..=4 {
            fs::write(&profile, format!("set -g version {}", i)).unwrap();
            manager
                .backup_profile(&profile, &format!("Fish backup {}", i))
                .unwrap();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }

        // Cleanup should cap at max_backups_per_file (3)
        let backups = manager.list_backups(&profile).unwrap();
        assert_eq!(backups.len(), 3);
        assert_eq!(backups[0].description, "Fish backup 4");

        // Overwrite and restore latest
        std::thread::sleep(std::time::Duration::from_millis(10));
        fs::write(&profile, "corrupted fish config").unwrap();
        manager.restore_latest(&profile).unwrap();
        assert_eq!(fs::read_to_string(&profile).unwrap(), "set -g version 4");
    }

    #[test]
    fn test_backup_and_restore_bashrc_profile() {
        let (manager, temp_dir) = create_test_backup_manager();
        let profile = create_test_profile(temp_dir.path(), ".bashrc", "export PATH=$PATH");

        let backup_path = manager.backup_profile(&profile, "Bash backup").unwrap();
        assert!(backup_path.exists());

        let backups = manager.list_backups(&profile).unwrap();
        assert_eq!(backups.len(), 1);
        assert_eq!(backups[0].description, "Bash backup");

        std::thread::sleep(std::time::Duration::from_millis(10));
        fs::write(&profile, "modified bashrc").unwrap();
        manager.restore_latest(&profile).unwrap();
        assert_eq!(fs::read_to_string(&profile).unwrap(), "export PATH=$PATH");
    }

    #[test]
    fn test_backup_and_immediate_restore_no_collision() {
        let (manager, temp_dir) = create_test_backup_manager();
        let profile = create_test_profile(temp_dir.path(), "profile.ps1", "original content");

        let backup_path = manager.backup_profile(&profile, "Initial backup").unwrap();
        assert!(backup_path.exists());

        fs::write(&profile, "edited content").unwrap();
        let restored = manager.restore_latest(&profile).unwrap();
        assert_eq!(restored.description, "Initial backup");
        assert_eq!(fs::read_to_string(&profile).unwrap(), "original content");

        let backups = manager.list_backups(&profile).unwrap();
        assert_eq!(backups.len(), 2);
        assert!(
            backups
                .iter()
                .any(|b| b.description == "Pre-restore safety backup")
        );
    }
}
