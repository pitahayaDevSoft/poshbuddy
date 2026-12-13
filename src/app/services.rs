use crate::app::models::*;
use crate::app::{contains_ignore_ascii_case, get_omp_binary};
use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::PathBuf;
use tokio::sync::mpsc;

impl App {
    /// Reads the current configuration file once and caches active segment types
    pub fn refresh_active_segments(&mut self) {
        let path = if let Some(p) = &self.active_config_path {
            p
        } else {
            self.active_segments.clear();
            return;
        };

        let mut active = HashSet::new();
        if let Ok(content) = fs::read_to_string(path)
            && let Ok(json) = serde_json::from_str::<serde_json::Value>(&content)
        {
            // Look in top-level segments
            if let Some(segments) = json.get("segments").and_then(|v| v.as_array()) {
                for s in segments {
                    if let Some(t) = s.get("type").and_then(|v| v.as_str()) {
                        active.insert(t.to_string());
                    }
                }
            }

            // Look in blocks
            if let Some(blocks) = json.get("blocks").and_then(|v| v.as_array()) {
                for block in blocks {
                    if let Some(segments) = block.get("segments").and_then(|v| v.as_array()) {
                        for s in segments {
                            if let Some(t) = s.get("type").and_then(|v| v.as_str()) {
                                active.insert(t.to_string());
                            }
                        }
                    }
                }
            }
        }
        self.active_segments = active;
    }

    /// Busca la ruta del archivo de configuración activo desde el perfil de PowerShell
    pub fn find_active_config_path(&self) -> Option<PathBuf> {
        for profile in &self.detected_profiles {
            if !profile.exists() {
                continue;
            }

            if let Ok(content) = fs::read_to_string(profile) {
                for line in content.lines() {
                    if line.trim_start().starts_with('#') {
                        continue;
                    }
                    if (line.contains("oh-my-posh init") || line.contains("ohmyposh init"))
                        && line.contains("--config")
                    {
                        // Intentar extraer la ruta entre comillas o después de --config
                        let parts: Vec<&str> = line.split("--config").collect();
                        if parts.len() > 1 {
                            let path_part = parts[1].trim();
                            // Tomar el contenido entre comillas si existe
                            let config_path = if let Some(quote) =
                                path_part.chars().next().filter(|c| *c == '"' || *c == '\'')
                            {
                                path_part.split(quote).nth(1).map(|s| s.to_string())
                            } else {
                                path_part.split_whitespace().next().map(|s| s.to_string())
                            };

                            if let Some(p_str) = config_path {
                                let path = PathBuf::from(p_str);
                                if path.exists() {
                                    return Some(path);
                                }
                            }
                        }
                    }
                }
            }
        }
        None
    }

    fn is_executable_file(path: &std::path::Path) -> bool {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::metadata(path)
                .map(|m| m.permissions().mode() & 0o111 != 0)
                .unwrap_or(false)
        }
        #[cfg(not(unix))]
        {
            let _ = path;
            true
        }
    }

    /// Detects the installed Oh My Posh binary name and optional fallback directory.
    pub fn detect_omp_binary() -> Option<(String, Option<PathBuf>)> {
        let binary_names: &[&str] = if cfg!(windows) {
            &["oh-my-posh.exe", "ohmyposh.exe"]
        } else {
            &["oh-my-posh", "ohmyposh"]
        };

        for &binary_name in binary_names {
            // 1. Try to spawn 'binary_name --version' directly
            if std::process::Command::new(binary_name)
                .arg("--version")
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .map(|s| s.success())
                .unwrap_or(false)
            {
                return Some((binary_name.to_string(), None));
            }
        }

        // 2. If not found, check common fallback paths
        let mut fallbacks = Vec::new();
        if cfg!(windows) {
            if let Some(local_appdata) = std::env::var_os("LOCALAPPDATA") {
                let local_path = PathBuf::from(local_appdata);
                fallbacks.push(
                    local_path
                        .clone()
                        .join("Programs")
                        .join("oh-my-posh")
                        .join("bin"),
                );
                fallbacks.push(local_path.join("Programs").join("ohmyposh").join("bin"));
            }
            if let Some(user_profile) = std::env::var_os("USERPROFILE") {
                let user_path = PathBuf::from(user_profile);
                fallbacks.push(
                    user_path
                        .join("AppData")
                        .join("Local")
                        .join("Programs")
                        .join("oh-my-posh")
                        .join("bin"),
                );
                fallbacks.push(
                    user_path
                        .join("AppData")
                        .join("Local")
                        .join("Programs")
                        .join("ohmyposh")
                        .join("bin"),
                );
                fallbacks.push(user_path.join(".oh-my-posh").join("bin"));
                fallbacks.push(user_path.join(".ohmyposh").join("bin"));
                fallbacks.push(user_path.join("scoop").join("shims"));
            }
        } else {
            if let Some(home) = dirs::home_dir() {
                fallbacks.push(home.join(".local").join("bin"));
                fallbacks.push(home.join(".cargo").join("bin"));
            }
            fallbacks.push(PathBuf::from("/usr/local/bin"));
            fallbacks.push(PathBuf::from("/usr/bin"));
            fallbacks.push(PathBuf::from("/home/linuxbrew/.linuxbrew/bin"));
            fallbacks.push(PathBuf::from("/opt/homebrew/bin"));
        }

        for dir in fallbacks {
            for &binary_name in binary_names {
                let bin_path = dir.join(binary_name);
                if bin_path.is_file() && Self::is_executable_file(&bin_path) {
                    return Some((binary_name.to_string(), Some(dir)));
                }
            }
        }

        None
    }

    /// Verifies if 'oh-my-posh' binary is present in the system PATH or fallback directories.
    /// If found in a fallback directory, dynamically prepends that directory to the process's PATH.
    pub fn check_omp_installed(&self) -> bool {
        let Some((binary_name, fallback_dir)) = Self::detect_omp_binary() else {
            return false;
        };

        if let Some(dir) = fallback_dir
            && let Some(paths) = std::env::var_os("PATH")
        {
            let mut current_paths: Vec<PathBuf> = std::env::split_paths(&paths).collect();
            if !current_paths.contains(&dir) {
                current_paths.insert(0, dir);
                if let Ok(new_path) = std::env::join_paths(current_paths) {
                    unsafe {
                        std::env::set_var("PATH", new_path);
                    }
                }
            }
        }

        let _ = crate::app::OMP_BINARY_NAME.set(binary_name);
        true
    }

    #[cfg(target_os = "linux")]
    fn get_active_shell_linux() -> Option<String> {
        if let Ok(stat) = std::fs::read_to_string("/proc/self/stat")
            && let Some(rpar) = stat.rfind(')')
        {
            let parts: Vec<&str> = stat[rpar + 1..].split_whitespace().collect();
            if parts.len() >= 2 {
                let ppid = parts[1];
                if let Ok(parent_comm) = std::fs::read_to_string(format!("/proc/{}/comm", ppid)) {
                    return Some(parent_comm.trim().to_string());
                }
            }
        }
        None
    }

    /// Detects the active shell name
    pub fn get_shell_name() -> String {
        #[cfg(target_os = "linux")]
        if let Some(parent_name) = Self::get_active_shell_linux() {
            match parent_name.as_str() {
                "bash" => return "Bash".to_string(),
                "zsh" => return "Zsh".to_string(),
                "fish" => return "Fish".to_string(),
                "pwsh" => return "PowerShell 7+".to_string(),
                "sh" => return "Sh".to_string(),
                _ => {}
            }
        }

        if let Ok(shell) = std::env::var("SHELL")
            && let Some(name) = std::path::Path::new(&shell)
                .file_name()
                .and_then(|n| n.to_str())
        {
            match name {
                "bash" => return "Bash".to_string(),
                "zsh" => return "Zsh".to_string(),
                "fish" => return "Fish".to_string(),
                "pwsh" => return "PowerShell 7+".to_string(),
                "sh" => return "Sh".to_string(),
                _ => return name.to_string(),
            }
        }

        if cfg!(windows) {
            if std::process::Command::new("pwsh.exe")
                .arg("-Version")
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .map(|s| s.success())
                .unwrap_or(false)
            {
                return "PowerShell 7+".to_string();
            }
            return "PowerShell (classic)".to_string();
        }

        "Unknown".to_string()
    }

    /// Detects the active terminal emulator name
    pub fn get_terminal_name() -> String {
        if std::env::var("WT_SESSION").is_ok() {
            return "Windows Terminal".to_string();
        }
        if let Ok(term_prog) = std::env::var("TERM_PROGRAM") {
            match term_prog.as_str() {
                "vscode" => return "VS Code Terminal".to_string(),
                "WezTerm" => return "WezTerm".to_string(),
                "Apple_Terminal" => return "Apple Terminal".to_string(),
                "iTerm.app" => return "iTerm2".to_string(),
                _ => {}
            }
        }
        if std::env::var("KITTY_PID").is_ok() {
            return "Kitty".to_string();
        }
        if std::env::var("WEZTERM_PANE").is_ok() {
            return "WezTerm".to_string();
        }
        if std::env::var("ALACRITTY_WINDOW_ID").is_ok() || std::env::var("ALACRITTY_LOG").is_ok() {
            return "Alacritty".to_string();
        }
        if std::env::var("GNOME_TERMINAL_SCREEN").is_ok() {
            return "GNOME Terminal".to_string();
        }
        if std::env::var("KONSOLE_VERSION").is_ok() {
            return "Konsole".to_string();
        }
        if let Ok(term) = std::env::var("TERM") {
            if term.contains("kitty") {
                return "Kitty".to_string();
            } else if term.contains("alacritty") {
                return "Alacritty".to_string();
            } else if term.contains("wezterm") {
                return "WezTerm".to_string();
            }
            return term;
        }

        if cfg!(windows) {
            "Legacy Console".to_string()
        } else {
            "Unknown Terminal".to_string()
        }
    }

    /// Checks the current terminal environment and shell capabilities
    pub fn gather_system_specs(has_nerd_font: bool) -> SystemSpecs {
        SystemSpecs {
            shell_name: Self::get_shell_name(),
            terminal_name: Self::get_terminal_name(),
            has_nerd_font,
        }
    }

    /// Runs full system diagnostics and returns a formatted report.
    pub fn run_diagnostics(&self) -> String {
        let diag = crate::diagnostic::Diagnostic::new();
        let specs = self
            .system_specs
            .clone()
            .unwrap_or_else(|| Self::gather_system_specs(self.has_nerd_font));

        let res = diag.run_full_diagnostics(
            &self.detected_profiles,
            self.active_config_path.as_ref(),
            self.has_nerd_font,
            &specs.shell_name,
            &specs.terminal_name,
        );

        diag.format_report(&res)
    }

    /// Dynamically identifies all active shell configuration profiles on the system.
    /// Detects profiles if they exist, or if the corresponding shell is installed.
    pub fn detect_profiles() -> Vec<PathBuf> {
        fn is_binary_in_path(name: &str) -> bool {
            let binary_name = if cfg!(windows) && !name.ends_with(".exe") {
                format!("{}.exe", name)
            } else {
                name.to_string()
            };

            if let Some(paths) = std::env::var_os("PATH") {
                for path in std::env::split_paths(&paths) {
                    if path.join(&binary_name).is_file() {
                        return true;
                    }
                }
            }
            false
        }

        let mut profiles = Vec::new();

        // 1. Try to guess standard paths first (Zero-latency)
        if let Some(docs) = dirs::document_dir() {
            let pwsh5 = docs
                .join("WindowsPowerShell")
                .join("Microsoft.PowerShell_profile.ps1");
            let pwsh7 = docs
                .join("PowerShell")
                .join("Microsoft.PowerShell_profile.ps1");
            if pwsh5.exists() {
                profiles.push(pwsh5);
            }
            if pwsh7.exists() {
                profiles.push(pwsh7);
            }
        }
        if let Some(config) = dirs::config_dir() {
            let pwsh_linux = config
                .join("powershell")
                .join("Microsoft.PowerShell_profile.ps1");
            if pwsh_linux.exists() {
                profiles.push(pwsh_linux);
            }
            let fish = config.join("fish").join("config.fish");
            if fish.exists() || is_binary_in_path("fish") {
                profiles.push(fish);
            }
        }
        if let Some(home) = dirs::home_dir() {
            let bashrc = home.join(".bashrc");
            if bashrc.exists() || is_binary_in_path("bash") {
                profiles.push(bashrc);
            }
            let bash_profile = home.join(".bash_profile");
            if bash_profile.exists() {
                profiles.push(bash_profile);
            }
            let profile = home.join(".profile");
            if profile.exists() {
                profiles.push(profile);
            }
            let zshrc = home.join(".zshrc");
            if zshrc.exists() || is_binary_in_path("zsh") {
                profiles.push(zshrc);
            }
            let zprofile = home.join(".zprofile");
            if zprofile.exists() {
                profiles.push(zprofile);
            }
        }

        // 2. Ask the shells (like powershell/pwsh) for their profiles if they are installed
        let shells = if cfg!(windows) {
            vec!["powershell", "pwsh"]
        } else {
            vec!["pwsh"]
        };
        for shell in shells {
            if is_binary_in_path(shell)
                && let Ok(out) = std::process::Command::new(shell)
                    .args(["-NoProfile", "-Command", "Write-Host -NoNewline $PROFILE"])
                    .output()
            {
                let path_str = String::from_utf8_lossy(&out.stdout).trim().to_string();
                if !path_str.is_empty() {
                    profiles.push(PathBuf::from(path_str));
                }
            }
        }

        profiles.sort();
        profiles.dedup();
        profiles
    }

    /// Heuristic to check if a Nerd Font is likely being used by the system.
    /// On Windows, queries the console registry.
    /// On Linux/macOS, uses fc-list or scans standard font directories.
    pub fn check_nerd_font() -> bool {
        if let Ok(term_prog) = std::env::var("TERM_PROGRAM")
            && term_prog == "vscode"
        {
            return true;
        }

        if cfg!(windows) {
            let output = std::process::Command::new("powershell")
                .args([
                    "-Command",
                    "(Get-ItemProperty -Path 'HKCU:\\Console' -ErrorAction SilentlyContinue).FaceName",
                ])
                .output();

            if let Ok(out) = output {
                let name = String::from_utf8_lossy(&out.stdout);
                if name.trim().is_empty() {
                    return true;
                }
                contains_ignore_ascii_case(&name, "nf")
                    || contains_ignore_ascii_case(&name, "nerd")
                    || contains_ignore_ascii_case(&name, "retina")
                    || contains_ignore_ascii_case(&name, "code")
                    || contains_ignore_ascii_case(&name, "meslo")
            } else {
                true
            }
        } else {
            // Linux / macOS
            // 1. Try using fc-list (fontconfig)
            let mut fc_list_checked = false;
            if let Ok(out) = std::process::Command::new("fc-list").output()
                && out.status.success()
            {
                let stdout = String::from_utf8_lossy(&out.stdout);
                if !stdout.trim().is_empty() {
                    fc_list_checked = true;
                }
                if contains_ignore_ascii_case(&stdout, "nerd")
                    || contains_ignore_ascii_case(&stdout, "nf")
                {
                    return true;
                }
            }

            // 2. Scan standard font directories
            let mut paths = Vec::new();
            if let Some(home) = dirs::home_dir() {
                paths.push(home.join(".local").join("share").join("fonts"));
                paths.push(home.join(".fonts"));
                paths.push(home.join("Library").join("Fonts"));
            }
            paths.push(PathBuf::from("/usr/share/fonts"));
            paths.push(PathBuf::from("/usr/local/share/fonts"));
            paths.push(PathBuf::from("/Library/Fonts"));

            for path in paths {
                if path.exists()
                    && let Ok(entries) = std::fs::read_dir(path)
                {
                    for entry in entries.flatten() {
                        let name = entry.file_name().to_string_lossy().to_string();
                        if contains_ignore_ascii_case(&name, "nerd")
                            || contains_ignore_ascii_case(&name, "nf")
                        {
                            return true;
                        }
                    }
                }
            }

            // If fontconfig definitively answered and found no Nerd Font, report false
            !fc_list_checked
        }
    }

    /// Returns a count of filtered themes without allocating a Vec
    pub fn filtered_themes_count(&self) -> usize {
        let filter = &self.filter;
        let local_count = self
            .themes
            .iter()
            .filter(|t| contains_ignore_ascii_case(&t.name, filter))
            .count();
        let remote_count = self
            .remote_themes
            .iter()
            .filter(|rt| {
                contains_ignore_ascii_case(&rt.name, filter)
                    && self
                        .themes
                        .binary_search_by(|t| t.name.cmp(&rt.name))
                        .is_err()
            })
            .count();
        local_count + remote_count
    }

    /// Returns a specific filtered theme without allocating a full Vec
    pub fn filtered_theme_at(&self, index: usize) -> Option<ThemeAsset> {
        let filter = &self.filter;

        let mut current_idx = 0;

        // Search Local
        for t in &self.themes {
            if contains_ignore_ascii_case(&t.name, filter) {
                if current_idx == index {
                    return Some(t.clone());
                }
                current_idx += 1;
            }
        }

        // Search Remote (only if not local)
        for rt in &self.remote_themes {
            if contains_ignore_ascii_case(&rt.name, filter)
                && self
                    .themes
                    .binary_search_by(|t| t.name.cmp(&rt.name))
                    .is_err()
            {
                if current_idx == index {
                    return Some(ThemeAsset {
                        name: rt.name.clone(),
                        is_local: false,
                        download_url: Some(rt.download_url.clone()),
                    });
                }
                current_idx += 1;
            }
        }

        None
    }

    /// Returns a specific filtered font without allocating a full Vec
    pub fn filtered_font_at(&self, index: usize) -> Option<FontAsset> {
        self.fonts
            .iter()
            .filter(|f| contains_ignore_ascii_case(&f.name, &self.fonts_filter))
            .nth(index)
            .cloned()
    }

    /// Returns a specific filtered segment without allocating a full Vec
    pub fn filtered_segment_at(&self, index: usize) -> Option<SegmentAsset> {
        self.segments
            .iter()
            .filter(|p| {
                contains_ignore_ascii_case(&p.name, &self.segments_filter)
                    || contains_ignore_ascii_case(&p.description, &self.segments_filter)
                    || contains_ignore_ascii_case(&p.category, &self.segments_filter)
            })
            .nth(index)
            .cloned()
    }

    /// Returns a unified list of filtered themes (Local + Unique Remote)
    pub fn filtered_themes(&self) -> Vec<ThemeAsset> {
        let filter = &self.filter;
        let mut unified = Vec::new();

        // Add Local
        for t in &self.themes {
            if contains_ignore_ascii_case(&t.name, filter) {
                unified.push(t.clone());
            }
        }

        // Add Remote (only if not local)
        for rt in &self.remote_themes {
            if contains_ignore_ascii_case(&rt.name, filter)
                && self
                    .themes
                    .binary_search_by(|t| t.name.cmp(&rt.name))
                    .is_err()
            {
                unified.push(ThemeAsset {
                    name: rt.name.clone(),
                    is_local: false,
                    download_url: Some(rt.download_url.clone()),
                });
            }
        }

        unified
    }

    /// Asynchronously fetches the official themes catalog from GitHub
    pub fn fetch_official_themes(&self, tx: mpsc::Sender<AppMessage>) {
        let themes_dir = self.themes_dir.clone();
        tokio::spawn(async move {
            crate::api::setup_app_task(tx, themes_dir).await;
        });
    }

    /// Returns a count of filtered fonts without allocating a Vec
    pub fn filtered_fonts_count(&self) -> usize {
        self.fonts
            .iter()
            .filter(|f| contains_ignore_ascii_case(&f.name, &self.fonts_filter))
            .count()
    }

    /// Returns the count of filtered segments without allocating a new Vec
    pub fn filtered_segments_count(&self) -> usize {
        self.segments
            .iter()
            .filter(|p| {
                contains_ignore_ascii_case(&p.name, &self.segments_filter)
                    || contains_ignore_ascii_case(&p.description, &self.segments_filter)
                    || contains_ignore_ascii_case(&p.category, &self.segments_filter)
            })
            .count()
    }

    /// Checks if a segment is active in the currently loaded Oh My Posh config
    pub fn is_segment_active(&self, segment: &SegmentAsset) -> bool {
        self.active_segments.contains(&segment.segment_type)
    }

    /// Returns default JSON structure and properties for a given segment type
    pub fn get_default_segment_json(segment_type: &str) -> serde_json::Value {
        let (template, fg, bg, props) = match segment_type {
            // --- Version Control ---
            "git" => (
                " {{ .HEAD }}{{ if .Working.Changed }} \u{f044} {{ .Working.String }}{{ end }}{{ if .Staging.Changed }} \u{f046} {{ .Staging.String }}{{ end }} ",
                "#ffffff",
                "#F59E0B",
                serde_json::json!({"branch_icon": "\u{e0a0} "}),
            ),
            "gitversion" => (
                " {{ if .MajorMinorPatch }}{{ .MajorMinorPatch }}{{ end }} ",
                "#ffffff",
                "#F59E0B",
                serde_json::json!({}),
            ),
            "fossil" => (
                " {{ if .Branch }}{{ .Branch }}{{ end }} ",
                "#ffffff",
                "#F59E0B",
                serde_json::json!({}),
            ),
            "mercurial" => (
                " {{ if .Branch }}{{ .Branch }}{{ end }} ",
                "#ffffff",
                "#F59E0B",
                serde_json::json!({}),
            ),
            "subversion" => (
                " {{ if .Branch }}{{ .Branch }}{{ end }} ",
                "#ffffff",
                "#F59E0B",
                serde_json::json!({}),
            ),
            "plastic" => (
                " {{ if .Branch }}{{ .Branch }}{{ end }} ",
                "#ffffff",
                "#F59E0B",
                serde_json::json!({}),
            ),
            "yadm" => (
                " {{ if .HEAD }}{{ .HEAD }}{{ end }} ",
                "#ffffff",
                "#F59E0B",
                serde_json::json!({}),
            ),

            // --- System & General ---
            "path" => (
                " {{ .Path }} ",
                "#ffffff",
                "#3B82F6",
                serde_json::json!({"style": "full"}),
            ),
            "session" => (
                " {{ if .UserName }}{{ .UserName }}{{ end }}{{ if .HostName }}@{{ .HostName }}{{ end }} ",
                "#ffffff",
                "#4B5563",
                serde_json::json!({}),
            ),
            "os" => (
                " {{ if .Icon }}{{ .Icon }}{{ end }} ",
                "#ffffff",
                "#374151",
                serde_json::json!({}),
            ),
            "shell" => (
                " {{ if .Name }}{{ .Name }}{{ end }} ",
                "#ffffff",
                "#4B5563",
                serde_json::json!({}),
            ),
            "battery" => (
                " {{ if .Error }}{{ .Error }}{{ else if .Icon }}{{ .Icon }} {{ .Percentage }}%{{ end }} ",
                "#ffffff",
                "#10B981",
                serde_json::json!({}),
            ),
            "executiontime" => (
                " {{ if .FormattedMs }}\u{f252} {{ .FormattedMs }}{{ end }} ",
                "#ffffff",
                "#F59E0B",
                serde_json::json!({}),
            ),
            "status" => (
                " {{ if .Error }}\u{f00d} {{ .Code }}{{ else }}\u{f00c}{{ end }} ",
                "#ffffff",
                "#EF4444",
                serde_json::json!({}),
            ),
            "exit" => (
                " {{ if gt .Code 0 }}\u{f00d} {{ .Code }}{{ else }}\u{f00c}{{ end }} ",
                "#ffffff",
                "#EF4444",
                serde_json::json!({}),
            ),
            "root" => (" \u{f0e7} ", "#ffffff", "#EF4444", serde_json::json!({})),
            "sysinfo" => (
                " \u{f4bc} {{ .PhysicalPercentUsed }}% ",
                "#ffffff",
                "#6B7280",
                serde_json::json!({"precision": 0}),
            ),
            "spotify" => (
                " {{ if .Track }}\u{f1bc} {{ .Artist }} - {{ .Track }}{{ end }} ",
                "#000000",
                "#1DB954",
                serde_json::json!({}),
            ),
            "weather" => (
                " {{ if .Weather }}{{ .Weather }} {{ .Temperature }}{{ end }} ",
                "#ffffff",
                "#3B82F6",
                serde_json::json!({}),
            ),
            "wakatime" => (
                " {{ if .CumulativeTotal }}\u{f017} {{ .CumulativeTotal.Text }}{{ end }} ",
                "#ffffff",
                "#000000",
                serde_json::json!({}),
            ),

            // --- Development & Languages ---
            "node" => (
                " {{ if .Full }}\u{e718} {{ .Full }}{{ end }} ",
                "#ffffff",
                "#10B981",
                serde_json::json!({}),
            ),
            "python" => (
                " {{ if .Full }}\u{e73c} {{ .Full }}{{ end }} ",
                "#ffffff",
                "#3B82F6",
                serde_json::json!({}),
            ),
            "rust" => (
                " {{ if .Full }}\u{e7a8} {{ .Full }}{{ end }} ",
                "#ffffff",
                "#F97316",
                serde_json::json!({}),
            ),
            "go" => (
                " {{ if .Full }}\u{e60e} {{ .Full }}{{ end }} ",
                "#ffffff",
                "#06B6D4",
                serde_json::json!({}),
            ),
            "dotnet" => (
                " {{ if .Full }}\u{e70c} {{ .Full }}{{ end }} ",
                "#ffffff",
                "#8B5CF6",
                serde_json::json!({}),
            ),
            "php" => (
                " {{ if .Full }}\u{e73d} {{ .Full }}{{ end }} ",
                "#ffffff",
                "#6366F1",
                serde_json::json!({}),
            ),
            "ruby" => (
                " {{ if .Full }}\u{e73b} {{ .Full }}{{ end }} ",
                "#ffffff",
                "#EF4444",
                serde_json::json!({}),
            ),
            "java" => (
                " {{ if .Full }}\u{e738} {{ .Full }}{{ end }} ",
                "#ffffff",
                "#F97316",
                serde_json::json!({}),
            ),
            "flutter" => (
                " {{ if .Full }}\u{0255} {{ .Full }}{{ end }} ",
                "#ffffff",
                "#0284C7",
                serde_json::json!({}),
            ),

            // --- Cloud & Containers ---
            "docker" => (
                " {{ if .Context }}\u{f308} {{ .Context }}{{ end }} ",
                "#ffffff",
                "#0284C7",
                serde_json::json!({}),
            ),
            "aws" => (
                " {{ if .Profile }}\u{e7ad} {{ .Profile }}{{ end }} ",
                "#ffffff",
                "#F59E0B",
                serde_json::json!({}),
            ),
            "az" => (
                " {{ if .Name }}\u{f0c2} {{ .Name }}{{ end }} ",
                "#ffffff",
                "#0284C7",
                serde_json::json!({}),
            ),
            "gcp" => (
                " {{ if .Project }}\u{e7b2} {{ .Project }}{{ end }} ",
                "#ffffff",
                "#EA4335",
                serde_json::json!({}),
            ),
            "kubectl" => (
                " {{ if .Context }}\u{2388} {{ .Context }}{{ end }} ",
                "#ffffff",
                "#3B82F6",
                serde_json::json!({}),
            ),
            "terraform" => (
                " {{ if .Workspace }}\u{f10c} {{ .Workspace }}{{ end }} ",
                "#ffffff",
                "#8B5CF6",
                serde_json::json!({}),
            ),

            // --- Time ---
            "time" => (
                " {{ .CurrentDate | date \"15:04:05\" }} ",
                "#ffffff",
                "#1F2937",
                serde_json::json!({}),
            ),

            // --- Generic Fallback for any other segment ---
            _ => (
                " {{ if .String }}{{ .String }}{{ else if .Text }}{{ .Text }}{{ else if .Full }}{{ .Full }}{{ end }} ",
                "#ffffff",
                "#61afef",
                serde_json::json!({}),
            ),
        };

        let mut seg_json = serde_json::json!({
            "type": segment_type,
            "style": "powerline",
            "powerline_symbol": "\u{e0b0}",
            "foreground": fg,
            "background": bg,
            "template": template
        });

        if let serde_json::Value::Object(ref mut map) = seg_json {
            match props.as_object() {
                Some(obj) if !obj.is_empty() => {
                    map.insert("properties".to_string(), props);
                }
                _ => {}
            }
        }

        seg_json
    }

    /// Adds a segment to the active configuration if not already present.
    pub fn add_segment(&mut self, segment_type: &str) -> io::Result<()> {
        let path = self
            .active_config_path
            .as_ref()
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "No active config found"))?;

        let content = fs::read_to_string(path)?;
        let mut json: serde_json::Value = serde_json::from_str(&content)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;

        let mut already_exists =
            json.get("segments")
                .and_then(|v| v.as_array())
                .is_some_and(|segs| {
                    segs.iter()
                        .any(|s| s.get("type").and_then(|v| v.as_str()) == Some(segment_type))
                });

        if !already_exists && let Some(blocks) = json.get("blocks").and_then(|v| v.as_array()) {
            for block in blocks {
                let contains = block
                    .get("segments")
                    .and_then(|v| v.as_array())
                    .is_some_and(|segs| {
                        segs.iter()
                            .any(|s| s.get("type").and_then(|v| v.as_str()) == Some(segment_type))
                    });
                if contains {
                    already_exists = true;
                    break;
                }
            }
        }

        if !already_exists {
            let new_segment = Self::get_default_segment_json(segment_type);
            if !json.get("blocks").is_some_and(|v| v.is_array()) {
                json["blocks"] = serde_json::json!([]);
            }
            let blocks = json
                .get_mut("blocks")
                .and_then(|v| v.as_array_mut())
                .ok_or_else(|| io::Error::other("Invalid 'blocks' array in config"))?;
            if blocks.is_empty() {
                blocks.push(serde_json::json!({
                    "type": "prompt",
                    "alignment": "left",
                    "segments": []
                }));
            }

            if let Some(segments) = blocks[0].get_mut("segments").and_then(|v| v.as_array_mut()) {
                segments.push(new_segment);
            } else {
                blocks[0]["segments"] = serde_json::json!([new_segment]);
            }

            let new_json =
                serde_json::to_string_pretty(&json).map_err(|e| io::Error::other(e.to_string()))?;
            fs::write(path, new_json)?;
            self.refresh_active_segments();
        }

        Ok(())
    }

    /// Removes all occurrences of a segment type from the active configuration.
    pub fn remove_segment(&mut self, segment_type: &str) -> io::Result<()> {
        let path = self
            .active_config_path
            .as_ref()
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "No active config found"))?;

        let content = fs::read_to_string(path)?;
        let mut json: serde_json::Value = serde_json::from_str(&content)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;

        if let Some(segments) = json.get_mut("segments").and_then(|v| v.as_array_mut()) {
            segments.retain(|s| s.get("type").and_then(|v| v.as_str()) != Some(segment_type));
        }

        if let Some(blocks) = json.get_mut("blocks").and_then(|v| v.as_array_mut()) {
            for block in blocks.iter_mut() {
                if let Some(segments) = block.get_mut("segments").and_then(|v| v.as_array_mut()) {
                    segments
                        .retain(|s| s.get("type").and_then(|v| v.as_str()) != Some(segment_type));
                }
            }
        }

        let new_json =
            serde_json::to_string_pretty(&json).map_err(|e| io::Error::other(e.to_string()))?;
        fs::write(path, new_json)?;
        self.refresh_active_segments();
        Ok(())
    }

    /// Moves a segment up/left or down/right within the primary prompt block.
    #[allow(dead_code)]
    pub fn move_segment(&mut self, segment_type: &str, move_up: bool) -> io::Result<()> {
        let path = self
            .active_config_path
            .as_ref()
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "No active config found"))?;

        let content = fs::read_to_string(path)?;
        let mut json: serde_json::Value = serde_json::from_str(&content)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;

        if let Some(blocks) = json.get_mut("blocks").and_then(|v| v.as_array_mut()) {
            for block in blocks.iter_mut() {
                let target_pos =
                    block
                        .get("segments")
                        .and_then(|v| v.as_array())
                        .and_then(|segs| {
                            segs.iter().position(|s| {
                                s.get("type").and_then(|v| v.as_str()) == Some(segment_type)
                            })
                        });

                if let (Some(segments), Some(idx)) = (
                    block.get_mut("segments").and_then(|v| v.as_array_mut()),
                    target_pos,
                ) {
                    if move_up && idx > 0 {
                        segments.swap(idx, idx - 1);
                        break;
                    } else if !move_up && idx + 1 < segments.len() {
                        segments.swap(idx, idx + 1);
                        break;
                    }
                }
            }
        }

        let new_json =
            serde_json::to_string_pretty(&json).map_err(|e| io::Error::other(e.to_string()))?;
        fs::write(path, new_json)?;
        self.refresh_active_segments();
        Ok(())
    }

    /// Surgical JSON edit to toggle a segment in the active Oh My Posh theme.
    pub fn toggle_segment(&mut self, segment: &SegmentAsset) -> io::Result<()> {
        if self.is_segment_active(segment) {
            self.remove_segment(&segment.segment_type)
        } else {
            self.add_segment(&segment.segment_type)
        }
    }

    /// Actualiza quirúrgicamente una sección del perfil de PowerShell envuelta en marcadores de PoshBuddy
    pub fn update_profile_safe(
        &self,
        profile: &std::path::Path,
        key: &str,
        content: &str,
        description: &str,
    ) -> io::Result<()> {
        let legacy_start = "# <PoshBuddy: START";
        let legacy_end = "# <PoshBuddy: END";
        let start_marker = format!("## POSHBUDDY AUTO-GENERATED CONFIG - START ({})", key);
        let end_marker = format!("## POSHBUDDY AUTO-GENERATED CONFIG - END ({})", key);

        let mut new_lines = Vec::new();
        let existing_content = if profile.exists() {
            fs::read_to_string(profile)?
        } else {
            String::new()
        };

        let mut inside_block = false;
        let mut found = false;

        for line in existing_content.lines() {
            let trimmed = line.trim();

            // 1. Purge legacy markers (Clean Migration)
            if trimmed.starts_with(legacy_start) || trimmed.starts_with(legacy_end) {
                continue;
            }

            // 2. Handle new standard markers
            if trimmed.starts_with(&start_marker) {
                inside_block = true;
                found = true;
                new_lines.push(start_marker.clone());
                new_lines.push(format!("## Description: {}", description));
                new_lines.push(content.to_string());
            } else if trimmed.starts_with(&end_marker) {
                inside_block = false;
                new_lines.push(end_marker.clone());
            } else if !inside_block {
                new_lines.push(line.to_string());
            }
        }

        if !found {
            if !existing_content.is_empty() && !existing_content.ends_with('\n') {
                new_lines.push(String::new());
            }
            new_lines.push(start_marker);
            new_lines.push(format!("## Description: {}", description));
            new_lines.push(content.to_string());
            new_lines.push(end_marker);
        }

        let line_ending = if cfg!(windows) { "\r\n" } else { "\n" };
        if let Some(parent) = profile.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(profile, new_lines.join(line_ending))?;
        Ok(())
    }

    /// Validates a font name against injection and path traversal characters
    pub fn is_valid_font_name(font_name: &str) -> bool {
        !font_name.is_empty()
            && !font_name.starts_with('-')
            && !font_name.contains("..")
            && font_name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ' '))
    }

    /// Triggers an asynchronous font installation via Oh My Posh CLI
    pub fn install_font(&self, font_name: String, tx: mpsc::Sender<AppMessage>) {
        let resolved_name = if !self.fonts.is_empty() {
            match self
                .fonts
                .iter()
                .find(|f| f.name.eq_ignore_ascii_case(&font_name))
            {
                Some(f) => f.name.clone(),
                None => {
                    let _ = tx.try_send(AppMessage::Error(format!(
                        "Invalid font name: {}",
                        font_name
                    )));
                    return;
                }
            }
        } else {
            font_name
        };

        if !Self::is_valid_font_name(&resolved_name) {
            let _ = tx.try_send(AppMessage::Error(format!(
                "Invalid font name: {}",
                resolved_name
            )));
            return;
        }

        let cmd = get_omp_binary();

        tokio::spawn(async move {
            let output = tokio::process::Command::new(cmd)
                .args(["font", "install", &resolved_name])
                .output()
                .await;

            match output {
                Ok(out) if out.status.success() => {
                    let _ = tx.send(AppMessage::FontInstalled(resolved_name)).await;
                }
                Ok(out) => {
                    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
                    let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
                    let detail = if !stderr.is_empty() {
                        stderr
                    } else if !stdout.is_empty() {
                        stdout
                    } else {
                        format!("exited with status {}", out.status)
                    };
                    let _ = tx
                        .send(AppMessage::Error(format!(
                            "Failed to install font '{}': {}",
                            resolved_name, detail
                        )))
                        .await;
                }
                Err(e) => {
                    let _ = tx.send(AppMessage::Error(e.to_string())).await;
                }
            }
        });
    }

    /// Installs all available fonts sequentially with progress reporting
    pub fn install_all_fonts(&self, tx: mpsc::Sender<AppMessage>) {
        let fonts = self.fonts.clone();
        let cmd = get_omp_binary();

        if fonts.is_empty() {
            let _ = tx.try_send(AppMessage::Error(
                "No fonts available to install.".to_string(),
            ));
            return;
        }

        tokio::spawn(async move {
            let total = fonts.len();
            for (idx, font) in fonts.iter().enumerate() {
                let current_name = font.name.clone();

                // Update progress before starting
                if tx
                    .send(AppMessage::MassFontProgress {
                        index: idx + 1,
                        total,
                        name: current_name.clone(),
                    })
                    .await
                    .is_err()
                {
                    return;
                }

                // Run installation for this specific font
                let output = tokio::process::Command::new(cmd)
                    .args(["font", "install", &current_name])
                    .output()
                    .await;

                match output {
                    Ok(out) if out.status.success() => {}
                    Ok(out) => {
                        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
                        let detail = if !stderr.is_empty() {
                            stderr
                        } else {
                            format!("exited with status {}", out.status)
                        };
                        let _ = tx
                            .send(AppMessage::Error(format!(
                                "Failed to install {}: {}",
                                current_name, detail
                            )))
                            .await;
                        return;
                    }
                    Err(e) => {
                        let _ = tx
                            .send(AppMessage::Error(format!(
                                "Failed to install {}: {}",
                                current_name, e
                            )))
                            .await;
                        return;
                    }
                }
            }

            let _ = tx
                .send(AppMessage::Success(
                    "All Nerd Fonts have been installed successfully!".to_string(),
                ))
                .await;
        });
    }

    async fn resolve_theme_path(
        theme: &ThemeAsset,
        themes_dir: &std::path::Path,
    ) -> Result<PathBuf, String> {
        let final_theme_path = if !theme.is_local {
            if let Some(url) = &theme.download_url {
                match crate::api::download_to_temp(&theme.name, url).await {
                    Ok(p) => p,
                    Err(e) => return Err(format!("Error downloading preview: {}", e)),
                }
            } else {
                return Err("No download URL provided for remote theme".to_string());
            }
        } else {
            themes_dir.join(format!("{}.omp.json", theme.name))
        };

        match final_theme_path.canonicalize() {
            Ok(p) => Ok(p),
            Err(_) => {
                if !final_theme_path.exists() {
                    return Err("Error: Theme file not found locally".to_string());
                }
                Ok(final_theme_path)
            }
        }
    }

    async fn generate_theme_preview(
        final_theme_path: &std::path::Path,
        cmd: &str,
    ) -> Result<String, String> {
        let mut cmd_obj = tokio::process::Command::new(cmd);

        // Get current working directory for a more realistic preview
        let current_dir = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));

        // IMPORTANT: Clear environment variables that might force OMP to use the current theme
        cmd_obj
            .env_remove("POSH_THEME")
            .env_remove("OMP_CONFIG")
            .env_remove("POSH_THEME_DIR")
            .kill_on_drop(true)
            .args([
                "print",
                "primary",
                "--config",
                &final_theme_path.to_string_lossy(),
                "--shell",
                "plain", // Using 'plain' avoids shell-specific fallback logic
                "--force",
                "--status",
                "0",
                "--pwd",
                &current_dir.to_string_lossy(),
                "--no-status",
            ]);

        // Set a strict timeout for the preview generation
        let output =
            tokio::time::timeout(std::time::Duration::from_millis(1500), cmd_obj.output()).await;

        match output {
            Ok(Ok(out)) => {
                let raw = String::from_utf8_lossy(&out.stdout).to_string();
                if raw.trim().is_empty() {
                    Err(" Error: Empty preview generated ".to_string())
                } else {
                    Ok(format!(" {}", raw.trim_end()))
                }
            }
            Ok(Err(e)) => Err(format!(" Command error: {}", e)),
            Err(_) => Err(" Timeout: Theme too complex for quick preview ".to_string()),
        }
    }

    /// Asynchronously generates a real prompt preview for a theme using isolation
    pub fn load_theme_preview(&mut self, theme: ThemeAsset, tx: mpsc::Sender<AppMessage>) {
        // 0. Check cache
        if let Some(cached) = self.theme_preview_cache.get(&theme.name) {
            self.theme_preview = cached.clone();
            if let Some(handle) = self.active_preview_task.take() {
                handle.abort();
            }
            return;
        }

        // 1. Cancel previous task if active to avoid race conditions
        if let Some(handle) = self.active_preview_task.take() {
            handle.abort();
        }

        // 2. Increment request ID to track the most recent request
        self.preview_request_id += 1;
        let current_id = self.preview_request_id;

        let theme_cloned = theme.clone();
        let themes_dir = self.themes_dir.clone();
        let cmd = get_omp_binary().to_string();

        let handle = tokio::spawn(async move {
            // Add a small debounce delay to avoid spamming requests when searching rapidly
            tokio::time::sleep(std::time::Duration::from_millis(150)).await;

            let final_theme_path = match Self::resolve_theme_path(&theme_cloned, &themes_dir).await
            {
                Ok(p) => p,
                Err(e) => {
                    let _ = tx
                        .send(AppMessage::ThemePreviewLoaded {
                            theme: theme_cloned,
                            preview: format!(" {}", e),
                            request_id: current_id,
                        })
                        .await;
                    return;
                }
            };

            let preview = match Self::generate_theme_preview(&final_theme_path, &cmd).await {
                Ok(p) => p,
                Err(e) => e,
            };

            let _ = tx
                .send(AppMessage::ThemePreviewLoaded {
                    theme: theme_cloned,
                    preview,
                    request_id: current_id,
                })
                .await;
        });

        self.active_preview_task = Some(handle);
    }

    /// Asynchronously renders a live preview of the currently active theme configuration.
    pub fn load_active_theme_preview(&self, tx: mpsc::Sender<AppMessage>) {
        let Some(config_path) = self.active_config_path.clone() else {
            return;
        };
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let cmd = get_omp_binary().to_string();

        handle.spawn(async move {
            if let Ok(preview) = Self::generate_theme_preview(&config_path, &cmd).await {
                let _ = tx.send(AppMessage::ActiveThemePreviewLoaded(preview)).await;
            }
        });
    }

    /// Checks if we are running inside the Kitty terminal
    pub fn is_kitty() -> bool {
        std::env::var("KITTY_PID").is_ok()
            || std::env::var("TERM")
                .map(|v| v.contains("kitty"))
                .unwrap_or(false)
    }

    /// Asynchronously generates a real font preview image using Kitty Graphics Protocol if on Kitty
    pub fn load_font_preview(&mut self, font: FontAsset, tx: mpsc::Sender<AppMessage>) {
        if !Self::is_kitty() {
            return;
        }

        if self.font_preview_cache.contains_key(&font.name) {
            return;
        }

        if let Some(handle) = self.active_font_preview_task.take() {
            handle.abort();
        }

        let font_name = font.name.clone();
        let handle = tokio::spawn(async move {
            // Find font path on the system using fc-match
            let font_query = format!("{} Nerd Font", font_name);
            let fc_match_out = tokio::process::Command::new("fc-match")
                .args([&font_query, "family", "file"])
                .output()
                .await;

            if let Ok(out) = fc_match_out {
                let stdout = String::from_utf8_lossy(&out.stdout);
                if let Some(pos) = stdout.find(":file=") {
                    let family = stdout[..pos].trim();
                    let font_path = stdout[pos + 6..].trim();

                    // Render preview only if matched family contains the selected font name
                    let clean_font_name = font_name.replace("Nerd Font", "").trim().to_lowercase();
                    if family.to_lowercase().contains(&clean_font_name) {
                        let text = format!("{}  󰛖  󰊤  poshbuddy", font_name);
                        let python_script = r#"import sys, io, base64
from PIL import Image, ImageDraw, ImageFont
font_path = sys.argv[1]
text = sys.argv[2]
try:
    font = ImageFont.truetype(font_path, 20)
    im = Image.new("RGBA", (450, 32), (13, 17, 23, 255))
    draw = ImageDraw.Draw(im)
    draw.text((10, 3), text, font=font, fill=(230, 237, 243, 255))
    buf = io.BytesIO()
    im.save(buf, "PNG")
    print(base64.b64encode(buf.getvalue()).decode("utf-8"))
except Exception:
    sys.exit(1)
"#;
                        let py_out = tokio::process::Command::new("python3")
                            .args(["-c", python_script, font_path, &text])
                            .output()
                            .await;

                        if let Ok(py_out) = py_out
                            && py_out.status.success()
                        {
                            let base64_image =
                                String::from_utf8_lossy(&py_out.stdout).trim().to_string();
                            if !base64_image.is_empty() {
                                let _ = tx
                                    .send(AppMessage::FontPreviewLoaded {
                                        font_name: font_name.clone(),
                                        base64_image,
                                    })
                                    .await;
                            }
                        }
                    }
                }
            }
        });

        self.active_font_preview_task = Some(handle);
    }

    /// Handles automatic installation of Oh My Posh via WinGet (Windows) or Homebrew/install script (Linux/macOS)
    pub fn install_omp(&self, tx: mpsc::Sender<AppMessage>) {
        use tokio::io::{AsyncBufReadExt, BufReader};

        tokio::spawn(async move {
            if tx
                .send(AppMessage::InstallProgress {
                    line: "Starting Oh My Posh installation...".to_string(),
                })
                .await
                .is_err()
            {
                return;
            }

            let installer_name;
            let child = if cfg!(windows) {
                installer_name = "Winget";
                tokio::process::Command::new("winget")
                    .args([
                        "install",
                        "JanDeDobbeleer.OhMyPosh",
                        "--accept-package-agreements",
                        "--accept-source-agreements",
                    ])
                    .stdout(std::process::Stdio::piped())
                    .stderr(std::process::Stdio::piped())
                    .spawn()
            } else {
                let has_brew = tokio::process::Command::new("brew")
                    .arg("--version")
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .status()
                    .await
                    .map(|s| s.success())
                    .unwrap_or(false);

                if has_brew {
                    installer_name = "Homebrew";
                    tokio::process::Command::new("brew")
                        .args(["install", "oh-my-posh"])
                        .stdout(std::process::Stdio::piped())
                        .stderr(std::process::Stdio::piped())
                        .spawn()
                } else {
                    installer_name = "Official Install Script";
                    let home_bin = dirs::home_dir()
                        .map(|h| h.join(".local").join("bin"))
                        .unwrap_or_else(|| std::path::PathBuf::from("/usr/local/bin"));

                    if !home_bin.exists() {
                        let _ = tokio::fs::create_dir_all(&home_bin).await;
                    }

                    tokio::process::Command::new("bash")
                        .env("POSHBUDDY_INSTALL_DIR", &home_bin)
                        .args([
                            "-c",
                            "curl -sSf https://ohmyposh.dev/install.sh | bash -s -- -d \"$POSHBUDDY_INSTALL_DIR\"",
                        ])
                        .stdout(std::process::Stdio::piped())
                        .stderr(std::process::Stdio::piped())
                        .spawn()
                }
            }
            .map_err(|e| e.to_string());

            match child {
                Ok(mut child) => {
                    let stdout_handle = child.stdout.take().map(|stdout| {
                        let tx_out = tx.clone();
                        tokio::spawn(async move {
                            let mut lines = BufReader::new(stdout).lines();
                            while let Ok(Some(line)) = lines.next_line().await {
                                let _ = tx_out.send(AppMessage::InstallProgress { line }).await;
                            }
                        })
                    });

                    let stderr_handle = child.stderr.take().map(|stderr| {
                        let tx_err = tx.clone();
                        tokio::spawn(async move {
                            let mut lines = BufReader::new(stderr).lines();
                            while let Ok(Some(line)) = lines.next_line().await {
                                let _ = tx_err.send(AppMessage::InstallProgress { line }).await;
                            }
                        })
                    });

                    let status = child.wait().await;
                    if let Some(h) = stdout_handle {
                        let _ = h.await;
                    }
                    if let Some(h) = stderr_handle {
                        let _ = h.await;
                    }

                    match status {
                        Ok(s) if s.success() => {
                            let _ = tx.send(AppMessage::InstallFinished).await;
                        }
                        _ => {
                            let _ = tx
                                .send(AppMessage::Error(format!(
                                    "Installation failed via {}",
                                    installer_name
                                )))
                                .await;
                        }
                    }
                }
                Err(e) => {
                    let _ = tx
                        .send(AppMessage::Error(format!(
                            "Could not start installer: {}",
                            e
                        )))
                        .await;
                }
            }
        });
    }

    /// Precise matching for plugin lines to avoid partial matches
    fn is_plugin_line(line: &str, plugin: &PluginAsset) -> bool {
        let trimmed = line.trim();
        if let Some(init) = &plugin.init_script {
            // Check for exact match of init script lines
            init.lines().any(|init_line| trimmed == init_line.trim())
        } else {
            // Check for exact "Import-Module <module_name>" pattern
            let module_pattern = format!("Import-Module {}", plugin.module_name);
            trimmed == module_pattern
                || trimmed.starts_with(&format!("Import-Module {} -", plugin.module_name))
        }
    }

    /// Checks if a plugin is currently 'activated' (imported) in at least one PowerShell profile
    pub fn is_plugin_active(&self, plugin: &PluginAsset) -> bool {
        for profile in &self.detected_profiles {
            if !profile.exists() {
                continue;
            }
            if let Ok(content) = fs::read_to_string(profile)
                && content
                    .lines()
                    .any(|line| Self::is_plugin_line(line, plugin))
            {
                return true;
            }
        }
        false
    }

    /// Elimina un bloque gestionado por PoshBuddy del perfil
    pub fn remove_profile_block(&self, profile: &std::path::Path, key: &str) -> io::Result<()> {
        if !profile.exists() {
            return Ok(());
        }

        let content = fs::read_to_string(profile)?;
        let legacy_start = "# <PoshBuddy: START";
        let legacy_end = "# <PoshBuddy: END";
        let start_marker = format!("## POSHBUDDY AUTO-GENERATED CONFIG - START ({})", key);
        let end_marker = format!("## POSHBUDDY AUTO-GENERATED CONFIG - END ({})", key);

        let mut new_lines = Vec::new();
        let mut inside_block = false;
        let mut found = false;

        for line in content.lines() {
            let trimmed = line.trim();

            // Purge both legacy and new markers
            if trimmed.starts_with(legacy_start) || trimmed.starts_with(legacy_end) {
                found = true;
                continue;
            }

            if trimmed.starts_with(&start_marker) {
                inside_block = true;
                found = true;
                continue;
            }
            if trimmed.starts_with(&end_marker) {
                inside_block = false;
                continue;
            }
            if !inside_block {
                new_lines.push(line.to_string());
            }
        }

        if found {
            fs::write(profile, new_lines.join("\n"))?;
        }
        Ok(())
    }

    /// Advanced 4-stage theme application flow: Download -> Verify -> Backup -> Apply
    async fn download_or_locate_theme(
        theme: &ThemeAsset,
        themes_dir: &std::path::Path,
    ) -> Result<PathBuf, String> {
        if theme.is_local {
            let name_clean = theme.name.replace(".omp.json", "");
            Ok(themes_dir.join(format!("{}.omp.json", name_clean)))
        } else {
            if !crate::api::check_internet_connectivity() {
                return Err("No internet connection detected. Check your network.".to_string());
            }

            if let Some(url) = &theme.download_url {
                let temp_dir = std::env::temp_dir();
                match crate::api::download_theme_file(&theme.name, url, &temp_dir).await {
                    Ok(p) => Ok(p),
                    Err(e) => Err(format!("Download failed: {}", e)),
                }
            } else {
                Err("Missing download URL for remote theme".to_string())
            }
        }
    }

    async fn verify_theme_json(source_path: &std::path::Path) -> Result<(), String> {
        match tokio::fs::read_to_string(source_path).await {
            Ok(content) => {
                if serde_json::from_str::<serde_json::Value>(&content).is_err() {
                    Err("Invalid theme JSON format".to_string())
                } else {
                    Ok(())
                }
            }
            Err(e) => Err(format!("Could not read theme file: {}", e)),
        }
    }

    fn backup_profiles(
        profiles: &[PathBuf],
        backup_manager: &crate::backup::BackupManager,
        theme_name: &str,
    ) -> Result<(), String> {
        for profile in profiles {
            if !profile.exists() {
                continue;
            }
            if let Err(e) = backup_manager
                .backup_profile(profile, &format!("Apply Theme Advanced: {}", theme_name))
            {
                return Err(format!("Backup failed: {}", e));
            }
        }
        Ok(())
    }

    async fn update_profiles_with_theme(
        profiles: &[PathBuf],
        theme_name: &str,
        theme_path: &std::path::Path,
    ) -> Result<(), String> {
        let start_marker = "## POSHBUDDY AUTO-GENERATED CONFIG - START (THEME)";
        let end_marker = "## POSHBUDDY AUTO-GENERATED CONFIG - END (THEME)";
        let line_ending = if cfg!(windows) { "\r\n" } else { "\n" };

        for profile in profiles {
            let file_name = profile
                .file_name()
                .map(|f| f.to_string_lossy().to_lowercase())
                .unwrap_or_default();

            let path_str = theme_path.to_string_lossy();
            let omp = get_omp_binary();
            let config_line = if file_name.contains("bash")
                || file_name == ".profile"
                || file_name == ".bash_profile"
            {
                format!("eval \"$({} init bash --config '{}')\"", omp, path_str)
            } else if file_name.contains("zsh") || file_name == ".zprofile" {
                format!("eval \"$({} init zsh --config '{}')\"", omp, path_str)
            } else if file_name.contains("fish") || file_name.ends_with(".fish") {
                format!("{} init fish --config '{}' | source", omp, path_str)
            } else {
                format!(
                    "{} init pwsh --config \"{}\" | Out-String | Invoke-Expression",
                    omp, path_str
                )
            };

            let existing_content = tokio::fs::read_to_string(profile).await.unwrap_or_default();
            let mut new_lines = Vec::new();
            let mut inside_block = false;
            let mut found = false;

            for line in existing_content.lines() {
                let trimmed = line.trim();
                if trimmed.starts_with("# <PoshBuddy: START")
                    || trimmed.starts_with("# <PoshBuddy: END")
                {
                    continue;
                }

                if trimmed.starts_with(start_marker) {
                    inside_block = true;
                    found = true;
                    new_lines.push(start_marker.to_string());
                    new_lines.push(format!(
                        "## Description: Apply Oh My Posh theme: {}",
                        theme_name
                    ));
                    new_lines.push(config_line.clone());
                } else if trimmed.starts_with(end_marker) {
                    inside_block = false;
                    new_lines.push(end_marker.to_string());
                } else if !inside_block {
                    new_lines.push(line.to_string());
                }
            }

            if !found {
                if !existing_content.is_empty() && !existing_content.ends_with('\n') {
                    new_lines.push(String::new());
                }
                new_lines.push(start_marker.to_string());
                new_lines.push(format!(
                    "## Description: Apply Oh My Posh theme: {}",
                    theme_name
                ));
                new_lines.push(config_line);
                new_lines.push(end_marker.to_string());
            }

            if let Some(parent) = profile.parent()
                && let Err(e) = tokio::fs::create_dir_all(parent).await
            {
                return Err(format!(
                    "Failed to create parent directory for profile: {}",
                    e
                ));
            }

            if let Err(e) = tokio::fs::write(profile, new_lines.join(line_ending)).await {
                return Err(format!("Profile update failed: {}", e));
            }
        }
        Ok(())
    }

    pub fn apply_theme_advanced(&mut self, theme: ThemeAsset, tx: mpsc::Sender<AppMessage>) {
        let name = theme.name.clone();
        let themes_dir = self.themes_dir.clone();
        let profiles = self.detected_profiles.clone();
        let backup_manager = self.backup_manager.clone();
        let tx_cloned = tx.clone();

        self.state = AppState::ApplyingProgress {
            name: name.clone(),
            stage: 0, // Preparing
            progress: 10.0,
        };

        tokio::spawn(async move {
            // Stage 0: Download/Locate
            if tx_cloned
                .send(AppMessage::InstallUpdate {
                    stage: 0,
                    percentage: 25.0,
                })
                .await
                .is_err()
            {
                return;
            }
            let source_path = match Self::download_or_locate_theme(&theme, &themes_dir).await {
                Ok(path) => path,
                Err(e) => {
                    let _ = tx_cloned.send(AppMessage::Error(e)).await;
                    return;
                }
            };

            // Stage 1: Verify (Try to parse as JSON)
            if tx_cloned
                .send(AppMessage::InstallUpdate {
                    stage: 1,
                    percentage: 50.0,
                })
                .await
                .is_err()
            {
                return;
            }
            if let Err(e) = Self::verify_theme_json(&source_path).await {
                let _ = tx_cloned.send(AppMessage::Error(e)).await;
                return;
            }

            // Stage 2: Backup
            if tx_cloned
                .send(AppMessage::InstallUpdate {
                    stage: 2,
                    percentage: 75.0,
                })
                .await
                .is_err()
            {
                return;
            }
            if let Err(e) = Self::backup_profiles(&profiles, &backup_manager, &name) {
                let _ = tx_cloned.send(AppMessage::Error(e)).await;
                return;
            }

            // Stage 3: Apply
            if tx_cloned
                .send(AppMessage::InstallUpdate {
                    stage: 3,
                    percentage: 90.0,
                })
                .await
                .is_err()
            {
                return;
            }

            let final_theme_path = if !theme.is_local {
                let dest = themes_dir.join(format!("{}.omp.json", theme.name));
                if let Err(e) = tokio::fs::copy(&source_path, &dest).await {
                    let _ = tx_cloned
                        .send(AppMessage::Error(format!("Failed to save theme: {}", e)))
                        .await;
                    return;
                }
                let _ = tokio::fs::remove_file(&source_path).await;
                dest
            } else {
                source_path
            };

            if let Err(e) =
                Self::update_profiles_with_theme(&profiles, &name, &final_theme_path).await
            {
                let _ = tx_cloned.send(AppMessage::Error(e)).await;
                return;
            }

            if tx_cloned
                .send(AppMessage::Success(format!(
                    "Theme '{}' applied successfully!",
                    name
                )))
                .await
                .is_err()
            {
                return;
            }
            let _ = tx_cloned
                .send(AppMessage::ThemeDownloaded(final_theme_path))
                .await;
        });
    }

    /// Toggles the activation state of a plugin by adding or removing it from all detected profiles
    pub fn toggle_plugin(&mut self, plugin: &PluginAsset) -> io::Result<()> {
        let is_active = self.is_plugin_active(plugin);
        let key = format!("PLUGIN_{}", plugin.module_name.to_uppercase());

        for profile in &self.detected_profiles {
            let file_name = profile
                .file_name()
                .map(|f| f.to_string_lossy().to_lowercase())
                .unwrap_or_default();

            // Skip non-PowerShell profiles for PowerShell plugin toggling
            if !file_name.ends_with(".ps1") {
                continue;
            }

            if profile.exists() {
                self.backup_manager
                    .backup_profile(profile, &format!("Toggle Plugin: {}", plugin.name))
                    .map_err(|e| io::Error::other(e.to_string()))?;
            }

            if is_active {
                self.remove_profile_block(profile, &key)?;
            } else {
                let payload = if let Some(init) = &plugin.init_script {
                    init.clone()
                } else {
                    format!(
                        "Import-Module {} -ErrorAction SilentlyContinue",
                        plugin.module_name
                    )
                };

                self.update_profile_safe(
                    profile,
                    &key,
                    &payload,
                    &format!("Plugin: {} - {}", plugin.name, plugin.description),
                )?;
            }
        }

        Ok(())
    }

    /// Restores the last backup created for all detected profiles
    /// Returns the number of successfully restored profiles
    pub fn restore_last_backup(&mut self) -> Result<usize, crate::backup::BackupError> {
        let mut restored_count = 0;

        for profile in &self.detected_profiles {
            if profile.exists() {
                match self.backup_manager.restore_latest(profile) {
                    Ok(_) => {
                        restored_count += 1;
                    }
                    Err(crate::backup::BackupError::BackupNotFound(_)) => {
                        // No hay backup para este perfil, ignorar
                    }
                    Err(e) => return Err(e),
                }
            }
        }

        Ok(restored_count)
    }

    /// Gets information about available backups for a specific profile
    pub fn get_backup_info(
        &self,
        profile_path: &std::path::Path,
    ) -> Vec<crate::backup::BackupInfo> {
        self.backup_manager
            .list_backups(profile_path)
            .unwrap_or_default()
    }

    /// Refreshes the total count of backups detected across all profiles
    pub fn refresh_backup_count(&mut self) {
        let mut count = 0;
        for profile in &self.detected_profiles {
            count += self.get_backup_info(profile).len();
        }
        self.total_backups = count;
    }

    /// Creates a manual backup of all detected PowerShell profiles
    pub fn create_manual_backup(&mut self) -> Result<(), String> {
        if self.detected_profiles.is_empty() {
            return Err("No PowerShell profiles detected".to_string());
        }

        let mut errors = Vec::new();
        for profile in &self.detected_profiles {
            // Manual backup for existing profiles
            if profile.exists()
                && let Err(e) = self
                    .backup_manager
                    .backup_profile(profile, "Manual backup from PoshBuddy")
            {
                errors.push(format!("{}: {}", profile.display(), e));
            }
        }

        // Refresh count after backup
        self.refresh_backup_count();
        if errors.is_empty() {
            Ok(())
        } else {
            Err(format!("Some backups failed: {}", errors.join("; ")))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::io::Write;
    use std::path::PathBuf;
    use tempfile::{NamedTempFile, tempdir};

    fn create_dummy_app(profiles: Vec<PathBuf>) -> App {
        let mut app = App::new();
        app.detected_profiles = profiles;
        app
    }

    #[test]
    fn test_refresh_active_segments_no_config() {
        let mut app = App::new();
        app.active_segments.insert("os".to_string());
        app.active_config_path = None;

        app.refresh_active_segments();

        assert!(app.active_segments.is_empty());
    }

    #[test]
    fn test_refresh_active_segments_invalid_json() {
        let mut file = NamedTempFile::new().unwrap();
        write!(file, "invalid json data").unwrap();

        let mut app = App::new();
        app.active_segments.insert("os".to_string());
        app.active_config_path = Some(file.path().to_path_buf());

        app.refresh_active_segments();

        // Should clear segments if JSON is invalid or file doesn't exist to match actual behavior
        assert_eq!(app.active_segments.len(), 0);
    }

    #[test]
    fn test_refresh_active_segments_top_level_segments() {
        let mut file = NamedTempFile::new().unwrap();
        write!(
            file,
            r#"{{
            "segments": [
                {{ "type": "os" }},
                {{ "type": "battery" }}
            ]
        }}"#
        )
        .unwrap();

        let mut app = App::new();
        app.active_config_path = Some(file.path().to_path_buf());

        app.refresh_active_segments();

        assert_eq!(app.active_segments.len(), 2);
        assert!(app.active_segments.contains("os"));
        assert!(app.active_segments.contains("battery"));
    }

    #[test]
    fn test_refresh_active_segments_blocks() {
        let mut file = NamedTempFile::new().unwrap();
        write!(
            file,
            r#"{{
            "blocks": [
                {{
                    "segments": [
                        {{ "type": "path" }},
                        {{ "type": "git" }}
                    ]
                }},
                {{
                    "segments": [
                        {{ "type": "node" }}
                    ]
                }}
            ]
        }}"#
        )
        .unwrap();

        let mut app = App::new();
        app.active_config_path = Some(file.path().to_path_buf());

        app.refresh_active_segments();

        assert_eq!(app.active_segments.len(), 3);
        assert!(app.active_segments.contains("path"));
        assert!(app.active_segments.contains("git"));
        assert!(app.active_segments.contains("node"));
    }

    #[test]
    fn test_find_active_config_path_no_profiles() {
        let app = create_dummy_app(vec![]);
        assert_eq!(app.find_active_config_path(), None);
    }

    #[test]
    fn test_add_and_remove_segment() {
        let mut file = NamedTempFile::new().unwrap();
        write!(
            file,
            r#"{{
            "blocks": [
                {{
                    "type": "prompt",
                    "alignment": "left",
                    "segments": [
                        {{ "type": "path" }}
                    ]
                }}
            ]
        }}"#
        )
        .unwrap();

        let mut app = App::new();
        app.active_config_path = Some(file.path().to_path_buf());
        app.refresh_active_segments();

        assert!(app.active_segments.contains("path"));
        assert!(!app.active_segments.contains("node"));

        // Add segment
        app.add_segment("node").unwrap();
        assert!(app.active_segments.contains("node"));

        // Remove segment
        app.remove_segment("node").unwrap();
        assert!(!app.active_segments.contains("node"));
    }

    #[test]
    fn test_move_segment() {
        let mut file = NamedTempFile::new().unwrap();
        write!(
            file,
            r#"{{
            "blocks": [
                {{
                    "type": "prompt",
                    "alignment": "left",
                    "segments": [
                        {{ "type": "path" }},
                        {{ "type": "git" }}
                    ]
                }}
            ]
        }}"#
        )
        .unwrap();

        let mut app = App::new();
        app.active_config_path = Some(file.path().to_path_buf());

        // Move "git" up (left)
        app.move_segment("git", true).unwrap();

        let content = std::fs::read_to_string(file.path()).unwrap();
        let json: serde_json::Value = serde_json::from_str(&content).unwrap();
        let first_seg = json["blocks"][0]["segments"][0]["type"].as_str().unwrap();
        assert_eq!(first_seg, "git");
    }

    #[test]
    fn test_valid_unquoted() {
        let temp_dir = tempdir().unwrap();
        let dir = temp_dir.path();
        let profile = dir.join("profile_unquoted.ps1");
        let target = dir.join("target_unquoted.json");

        fs::write(&target, "{}").unwrap();
        fs::write(
            &profile,
            format!(
                "oh-my-posh init powershell --config {} | Out-String | Invoke-Expression\n",
                target.display()
            ),
        )
        .unwrap();

        let app = create_dummy_app(vec![profile.clone()]);
        assert_eq!(app.find_active_config_path(), Some(target.clone()));
    }

    #[test]
    fn test_valid_double_quoted() {
        let temp_dir = tempdir().unwrap();
        let dir = temp_dir.path();
        let profile = dir.join("profile_quoted.ps1");
        let target = dir.join("target quoted.json");

        fs::write(&target, "{}").unwrap();
        fs::write(
            &profile,
            format!(
                "oh-my-posh init powershell --config \"{}\" | Out-String | Invoke-Expression\n",
                target.display()
            ),
        )
        .unwrap();

        let app = create_dummy_app(vec![profile.clone()]);
        assert_eq!(app.find_active_config_path(), Some(target.clone()));
    }

    #[test]
    fn test_valid_single_quoted() {
        let temp_dir = tempdir().unwrap();
        let dir = temp_dir.path();
        let profile = dir.join("profile_single.ps1");
        let target = dir.join("target single.json");

        fs::write(&target, "{}").unwrap();
        fs::write(
            &profile,
            format!(
                "oh-my-posh init powershell --config '{}' | Out-String | Invoke-Expression\n",
                target.display()
            ),
        )
        .unwrap();

        let app = create_dummy_app(vec![profile.clone()]);
        assert_eq!(app.find_active_config_path(), Some(target.clone()));
    }

    #[test]
    fn test_file_not_exist() {
        let temp_dir = tempdir().unwrap();
        let dir = temp_dir.path();
        let profile = dir.join("profile_missing.ps1");
        let target = dir.join("target_missing.json");

        fs::write(
            &profile,
            format!(
                "oh-my-posh init powershell --config \"{}\" | Out-String | Invoke-Expression\n",
                target.display()
            ),
        )
        .unwrap();

        let app = create_dummy_app(vec![profile.clone()]);
        assert_eq!(app.find_active_config_path(), None);
    }

    #[test]
    fn test_malformed_config() {
        let temp_dir = tempdir().unwrap();
        let dir = temp_dir.path();
        let profile = dir.join("profile_malformed.ps1");

        fs::write(&profile, "oh-my-posh init powershell --config\n").unwrap();

        let app = create_dummy_app(vec![profile.clone()]);
        assert_eq!(app.find_active_config_path(), None);
    }

    #[test]
    fn test_is_valid_font_name() {
        assert!(App::is_valid_font_name("FiraCode"));
        assert!(App::is_valid_font_name("JetBrainsMono"));
        assert!(App::is_valid_font_name("Meslo LG-S_v1.2"));

        assert!(!App::is_valid_font_name(""));
        assert!(!App::is_valid_font_name("--help"));
        assert!(!App::is_valid_font_name("../etc/passwd"));
        assert!(!App::is_valid_font_name("FiraCode; rm -rf /"));
        assert!(!App::is_valid_font_name("Font$(whoami)"));
    }

    #[test]
    fn test_backup_profiles_skips_nonexistent_profiles() {
        let temp_dir = tempdir().unwrap();
        let existing = temp_dir.path().join(".bashrc");
        let missing = temp_dir.path().join(".zshrc");
        fs::write(&existing, "export FOO=1\n").unwrap();

        let backup_manager =
            crate::backup::BackupManager::with_dir(temp_dir.path().join("backups"), 3);
        let res = App::backup_profiles(&[existing.clone(), missing], &backup_manager, "bubbles");
        assert!(res.is_ok());
        assert_eq!(backup_manager.list_backups(&existing).unwrap().len(), 1);
    }

    #[test]
    fn test_find_active_config_path_skips_commented_lines() {
        let temp_dir = tempdir().unwrap();
        let dir = temp_dir.path();
        let profile = dir.join(".zshrc");
        let commented_theme = dir.join("commented.omp.json");
        let active_theme = dir.join("active.omp.json");

        fs::write(&commented_theme, "{}").unwrap();
        fs::write(&active_theme, "{}").unwrap();
        fs::write(
            &profile,
            format!(
                "# eval \"$(oh-my-posh init zsh --config '{}')\"\neval \"$(oh-my-posh init zsh --config '{}')\"\n",
                commented_theme.display(),
                active_theme.display()
            ),
        )
        .unwrap();

        let app = create_dummy_app(vec![profile]);
        assert_eq!(app.find_active_config_path(), Some(active_theme));
    }

    #[test]
    fn test_add_segment_respects_top_level_segments_and_null_blocks() {
        let mut file = NamedTempFile::new().unwrap();
        write!(
            file,
            r#"{{
            "blocks": null,
            "segments": [
                {{ "type": "git" }}
            ]
        }}"#
        )
        .unwrap();

        let mut app = App::new();
        app.active_config_path = Some(file.path().to_path_buf());
        app.refresh_active_segments();

        // Already present in top-level "segments" — should be a no-op
        app.add_segment("git").unwrap();
        let content_after_existing = fs::read_to_string(file.path()).unwrap();
        let json_after_existing: serde_json::Value =
            serde_json::from_str(&content_after_existing).unwrap();
        assert!(json_after_existing["blocks"].is_null());

        // Adding a new segment when "blocks" is null should replace null with an array rather than panicking
        app.add_segment("node").unwrap();
        assert!(app.active_segments.contains("node"));
    }
}
