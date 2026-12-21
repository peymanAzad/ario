use super::*;

fn sandbox() -> std::path::PathBuf {
    let root = std::env::temp_dir().join(format!("ario-login-{:x}", rand::random::<u64>()));
    fs::create_dir(&root).unwrap();
    root
}

fn target() -> ManagedServerTarget {
    managed_server_target(true, "http://[::1]:49213").unwrap()
}

#[test]
fn announcement_survives_relaunch_and_preserves_custom_settings() {
    let dir = sandbox();
    let path = dir.join("tui.toml");
    for initial in [
        "# prior release\nmouse_enabled = false\n[custom_theme]\n",
        "[onboarding]\n# keep me\nbrowser_extension_announced = false # shown once\n",
        "[onboarding] # existing table\nother_setting = 42\n",
    ] {
        fs::write(&path, initial).unwrap();
        let old: TuiConfig = toml::from_str(initial).unwrap();
        assert!(!old.onboarding.browser_extension_announced);
        set_true(&path, "onboarding", "browser_extension_announced").unwrap();
        let saved = fs::read_to_string(&path).unwrap();
        let new: TuiConfig = toml::from_str(&saved).unwrap();
        assert!(new.onboarding.browser_extension_announced);
        assert_eq!(old.mouse_enabled, new.mouse_enabled);
        for line in initial.lines() {
            assert!(saved.contains(&line.replace("announced = false", "announced = true")));
        }
        set_true(&path, "onboarding", "browser_extension_announced").unwrap();
        assert_eq!(saved, fs::read_to_string(&path).unwrap());
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn login_edit_preserves_comments_and_unknown_keys_and_rejects_invalid_toml() {
    let dir = sandbox();
    let path = dir.join("server.toml");
    let original = toml::to_string_pretty(&server_config::ServerConfig::default()).unwrap();
    for setting in ["start_daemon_on_login = false # note", ""] {
        let before = original.replace("start_daemon_on_login = false", setting)
            + "\n[extra]\nexample = 'start_daemon_on_login = false'\n";
        fs::write(&path, &before).unwrap();
        set_true(&path, "settings", "start_daemon_on_login").unwrap();
        let saved = fs::read_to_string(&path).unwrap();
        let config: server_config::ServerConfig = toml::from_str(&saved).unwrap();
        assert!(config.settings.start_daemon_on_login);
        assert!(saved.contains("example = 'start_daemon_on_login = false'"));
        if !setting.is_empty() {
            assert_eq!(saved, before.replacen("false # note", "true # note", 1));
        }
    }
    for invalid in ["[settings", "[settings]\nstart_daemon_on_login = 1"] {
        fs::write(&path, invalid).unwrap();
        assert!(set_true(&path, "settings", "start_daemon_on_login").is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), invalid);
    }
    fs::remove_dir_all(dir).unwrap();
}

#[cfg(unix)]
#[test]
fn linux_prefers_systemd_migrates_between_backends_and_removes_only_its_files() {
    let root = sandbox();
    let unit = root.join("systemd/user/ario-daemon.service");
    let link = root.join("systemd/user/graphical-session.target.wants/ario-daemon.service");
    let desktop = root.join("autostart/ario-daemon.desktop");
    let path = Some("/test/Ario 100%/ario_daemon");
    let systemd = |_: &[&str]| true;
    assert_eq!(
        linux::reconcile(&root, path, target(), systemd).unwrap(),
        "systemd user service"
    );
    let text = fs::read_to_string(&unit).unwrap();
    assert!(text.contains("Ario 100%%/ario_daemon"));
    assert!(text.contains("--on-login --host ::1 --port 49213"));
    assert!(!text.contains("--tui-managed"));
    assert_eq!(fs::read_link(&link).unwrap(), unit);
    assert!(!desktop.exists());
    linux::reconcile(&root, path, target(), |args| {
        assert_eq!(args[0], "is-active");
        true
    })
    .unwrap();
    assert_eq!(
        linux::reconcile(&root, path, target(), |_| false).unwrap(),
        "XDG Autostart"
    );
    assert!(!unit.exists() && !link.is_symlink());
    assert!(
        fs::read_to_string(&desktop)
            .unwrap()
            .contains("Exec=\"/test/Ario 100%%/ario_daemon\" --on-login")
    );
    linux::reconcile(&root, path, target(), systemd).unwrap();
    assert!(!desktop.exists());
    linux::reconcile(&root, None, target(), |_| false).unwrap();
    assert!(!unit.exists() && !link.is_symlink());
    linux::reconcile(&root, path, target(), |args| args[0] != "daemon-reload").unwrap();
    assert!(desktop.exists() && !unit.exists() && !link.is_symlink());
    linux::reconcile(&root, None, target(), |_| false).unwrap();
    assert!(!desktop.exists());
    // A filesystem that cannot store the user service link still supports XDG.
    fs::remove_dir(link.parent().unwrap()).unwrap();
    fs::write(link.parent().unwrap(), "reserved").unwrap();
    linux::reconcile(&root, path, target(), systemd).unwrap();
    assert!(desktop.exists() && !unit.exists());
    fs::remove_file(link.parent().unwrap()).unwrap();
    fs::create_dir_all(link.parent().unwrap()).unwrap();
    fs::write(&unit, "[Service]\nExecStart=/bin/true").unwrap();
    std::os::unix::fs::symlink(&unit, &link).unwrap();
    assert!(linux::reconcile(&root, None, target(), systemd).is_err());
    assert!(unit.exists() && link.is_symlink());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn launch_agent_escapes_paths_and_preserves_user_files() {
    let root = sandbox();
    let path = root.join("test.plist");
    let plist = macos::plist("/opt/A & B/<ario>", target());
    assert!(plist.contains("A &amp; B/&lt;ario&gt;"));
    assert!(plist.contains("<string>--on-login</string>"));
    assert!(plist.contains("<string>49213</string>"));
    assert!(managed_file(&path, Some(&plist)).unwrap());
    assert!(!managed_file(&path, Some(&plist)).unwrap());
    #[cfg(target_os = "macos")]
    assert!(
        std::process::Command::new("/usr/bin/plutil")
            .arg("-lint")
            .arg(&path)
            .status()
            .unwrap()
            .success()
    );
    assert!(managed_file(&path, None).unwrap());
    fs::write(&path, "custom").unwrap();
    assert!(managed_file(&path, Some(&plist)).is_err());
    assert!(managed_file(&path, None).is_err());
    assert_eq!(fs::read_to_string(path).unwrap(), "custom");
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn login_keeps_idle_daemon_but_respects_explicit_exit_policies() {
    use StopManagedDaemon::*;
    assert_eq!(exit_policy(WhenIdle, true), Never);
    assert_eq!(exit_policy(WhenIdle, false), WhenIdle);
    assert_eq!(exit_policy(Always, true), Always);
    assert_eq!(exit_policy(Never, true), Never);
}
