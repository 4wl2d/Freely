use super::*;

fn write_fixture(path: &Path) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, b"synthetic").unwrap();
}

#[test]
fn cleanup_keeps_platform_grok_paths_excluded_after_validation() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("Freely/Desktop");
    let excluded = Uuid::new_v4();
    let run = root.join("GrokRuns").join(excluded.to_string());
    let legacy = root.join("GrokRuns").join(Uuid::new_v4().to_string());
    let cache = run.join("work/cache");
    let legacy_cache = legacy.join("work/cache");
    write_fixture(&cache);
    write_fixture(&legacy_cache);
    validate_desktop_cleanup_files_excluding_grok_runs(&root, &[excluded]).unwrap();

    fs::rename(&run, directory.path().join("original")).unwrap();
    fs::create_dir_all(cache.parent().unwrap()).unwrap();
    fs::write(&cache, b"replacement").unwrap();
    clear_desktop_files_excluding_grok_runs(&root, &[excluded]).unwrap();
    assert_eq!(fs::read(&cache).unwrap(), b"replacement");
    assert!(!legacy_cache.exists());
}

#[test]
fn export_rejects_installer_and_cli_workspaces_but_keeps_other_folders_available() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("Freely/Desktop");
    for managed in [
        "Models/.install-36d93a35-0789-4ce7-aeae-655dd68b6ec6",
        "Models/whisper-base-q5_1-5359861c739e955e79d9a303bcbc70fb988958b1",
        "GrokRuns/36d93a35-0789-4ce7-aeae-655dd68b6ec6/work",
        "GrokRuns/.freely-managed-v1/36d93a35-0789-4ce7-aeae-655dd68b6ec6/work",
        "GrokGroupReceipts",
        "GrokGroupReceipts/QuarantineV2/36d93a35-0789-4ce7-aeae-655dd68b6ec6",
    ] {
        let managed = root.join(managed);
        fs::create_dir_all(&managed).unwrap();
        assert!(export_destination_is_managed(&root, &managed.join("meeting.md")).unwrap());
    }
    let other = root.join("Models/User reports");
    fs::create_dir_all(&other).unwrap();
    assert!(!export_destination_is_managed(&root, &other.join("meeting.md")).unwrap());
    assert!(!export_destination_is_managed(&root, &dir.path().join("meeting.txt")).unwrap());
}

#[cfg(unix)]
#[test]
fn export_rejects_a_link_into_a_managed_model_installation() {
    use std::os::unix::fs::symlink;

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("Freely/Desktop");
    let model = root.join("Models/.install-36d93a35-0789-4ce7-aeae-655dd68b6ec6");
    let written = model.join("meeting.txt");
    write_fixture(&written);
    let directory_link = dir.path().join("model-folder");
    let file_link = dir.path().join("meeting.txt");
    symlink(&model, &directory_link).unwrap();
    symlink(&written, &file_link).unwrap();
    assert!(export_destination_is_managed(&root, &directory_link.join("new.txt")).unwrap());
    assert!(export_destination_is_managed(&root, &file_link).unwrap());
}

#[test]
fn clears_owned_files_without_parsing_settings_and_preserves_other_data() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("Freely/Desktop");
    let owned = [
        "settings.json",
        ".settings.json.tmp",
        "Shell/shell-state.json",
        "Shell/shell-state.tmp",
        "Models/active-model",
        "Models/whisper-base-q5_1-5359861c739e955e79d9a303bcbc70fb988958b1/model",
        "Models/.download-ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad/part",
        "Models/.install-36d93a35-0789-4ce7-aeae-655dd68b6ec6/part",
        "Models/.previous-nemo128-onnx-8f23f0c03c8761650bdb5b40aaf3e40d2c15f1ce/model",
        "GrokBuildAccount/auth.json",
        "GrokRuns/36d93a35-0789-4ce7-aeae-655dd68b6ec6/work/cache",
        "ChatGptPlan/36d93a35-0789-4ce7-aeae-655dd68b6ec6.dpapi",
        "ChatGptPlan/36d93a35-0789-4ce7-aeae-655dd68b6ec6.staging",
        "display-share.json",
        "display-share-control-v1",
        WINDOWS_PANEL_POSITION_FILE,
        WINDOWS_PANEL_POSITION_STAGING,
        WINDOWS_EXPANDED_POSITION_FILE,
        WINDOWS_EXPANDED_POSITION_STAGING,
        ".display-share-36d93a35-0789-4ce7-aeae-655dd68b6ec6",
        ".display-share-control-v1-0123456789abcdef0123456789abcdef.tmp",
    ];
    for path in owned {
        write_fixture(&root.join(path));
    }
    let preserved = [
        root.join("export.md"),
        root.join("Shell/export.md"),
        root.join("GrokBuildAccount/export.md"),
        root.join("GrokRuns/other/export.md"),
        root.join("ChatGptPlan/export.dpapi"),
        root.join("ChatGptPlan/36d93a35-0789-4ce7-aeae-655dd68b6ec6.lock"),
        root.join("Models/.install.lock"),
        root.join("Models/export.md"),
        root.join("Models/unknown/model"),
        root.join(".settings.lock"),
        root.join("display-share-owner.lock"),
        root.join(".display-share-unrelated"),
        dir.path().join("Freely/preferences.json"),
        dir.path().join("Freely/Models/legacy"),
        dir.path().join("MeetingCopilot/preferences.json"),
        dir.path().join("Downloads/meeting.md"),
    ];
    for path in &preserved {
        write_fixture(path);
    }

    validate_desktop_cleanup_root(&root).unwrap();
    validate_desktop_cleanup_files(&root).unwrap();
    clear_desktop_files(&root).unwrap();
    clear_desktop_files(&root).unwrap();

    for path in owned {
        assert!(!root.join(path).exists(), "{path}");
    }
    for path in preserved {
        assert_eq!(fs::read(path).unwrap(), b"synthetic");
    }
}

#[test]
fn keeps_nested_meeting_exports_in_place_and_removes_private_grok_scratch() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("Freely/Desktop");
    let model = root.join("Models/whisper-base-q5_1-5359861c739e955e79d9a303bcbc70fb988958b1");
    let run = root.join("GrokRuns/36d93a35-0789-4ce7-aeae-655dd68b6ec6");
    let other_run = root.join("GrokRuns/c9d319eb-e42b-432e-bad9-ffb747f954ba");
    let owned_request = other_run.join("27cef73a-3635-45b4-85e5-1349b9b84222");

    let exports = [
        model.join("nested/Transcript.TXT"),
        model.join("tokens.txt"),
        run.join("work/summary.MD"),
        run.join("work/nested/freely.md"),
        other_run.join("freely.md"),
        owned_request.join("work/summary.md"),
    ];
    for path in &exports {
        write_fixture(path);
    }
    let same_size_token_export = vec![b'x'; PARAKEET_VOCAB_BYTES];
    fs::write(model.join("tokens.txt"), &same_size_token_export).unwrap();

    let owned = [
        model.join("model.bin"),
        model.join("unused/metadata.json"),
        run.join("home/config.toml"),
        run.join("prompt.json"),
        run.join("freely.md"),
        owned_request.join("freely.md"),
    ];
    for path in &owned {
        write_fixture(path);
    }
    for directory in [&run, &owned_request] {
        fs::write(
            directory.join("freely.md"),
            format!("{GROK_RUN_PROFILE_HEADER}private scratch"),
        )
        .unwrap();
    }

    clear_desktop_files(&root).unwrap();
    clear_desktop_files(&root).unwrap();

    for path in exports {
        let data = fs::read(&path).unwrap();
        let expected: &[u8] = if path.ends_with("tokens.txt") {
            &same_size_token_export
        } else {
            b"synthetic"
        };
        assert_eq!(data, expected, "{}", path.display());
    }
    for path in owned {
        assert!(!path.exists(), "{}", path.display());
    }
    assert!(!model.join("unused").exists());
    assert!(!run.join("home").exists());
}

#[cfg(unix)]
#[test]
fn rejects_linked_root_or_owned_tree_without_deleting_any_files() {
    use std::os::unix::fs::symlink;

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("Freely/Desktop");
    let external = dir.path().join("external");
    write_fixture(&external.join("settings.json"));
    fs::create_dir_all(root.parent().unwrap()).unwrap();
    symlink(&external, &root).unwrap();
    assert!(validate_desktop_cleanup_root(&root).is_err());
    assert!(clear_desktop_files(&root).is_err());

    fs::remove_file(&root).unwrap();
    write_fixture(&root.join("settings.json"));
    let model = root.join("Models/parakeet-tdt-v3-int8-7dd20fe6b1797d35f5e3307e8b1732d9a178edfe");
    fs::create_dir_all(&model).unwrap();
    symlink(&external, model.join("linked")).unwrap();
    assert!(validate_desktop_cleanup_files(&root).is_err());
    assert!(clear_desktop_files(&root).is_err());
    assert!(root.join("settings.json").exists());
    assert!(external.join("settings.json").exists());
}
