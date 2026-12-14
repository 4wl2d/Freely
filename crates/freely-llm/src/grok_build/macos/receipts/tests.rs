use super::*;

fn private_test_profile(directory: &tempfile::TempDir) -> PathBuf {
    let profile = directory.path().join("Freely").join("Desktop");
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&profile)
        .unwrap();
    profile.canonicalize().unwrap()
}

fn quarantine_fixture(profile: &Path) -> (MacGrokWorkspace, PathBuf, File, File) {
    let runs = managed_workspace_root(profile);
    let (workspace, owner) = MacGrokWorkspace::create(profile, Uuid::new_v4()).unwrap();
    let receipts = open_directory(&profile.join(RECEIPT_DIRECTORY)).unwrap();
    let quarantine = quarantine_directory(&receipts).unwrap();
    (owner, workspace, open_directory(&runs).unwrap(), quarantine)
}

#[test]
fn creating_managed_workspaces_refuses_symlink_parents_without_creating_children() {
    for managed_link in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let profile = private_test_profile(&dir);
        let outside = dir.path().join("unrelated");
        fs::create_dir(&outside).unwrap();
        let runs = profile.join("GrokRuns");
        let alias = if managed_link {
            DirBuilder::new().mode(0o700).create(&runs).unwrap();
            managed_workspace_root(&profile)
        } else {
            runs
        };
        std::os::unix::fs::symlink(&outside, alias).unwrap();

        assert!(MacGrokWorkspace::create(&profile, Uuid::new_v4()).is_err());
        assert!(fs::read_dir(outside).unwrap().next().is_none());
        assert!(!profile.join(RECEIPT_DIRECTORY).exists());
    }
}

#[test]
fn staging_writes_only_to_the_held_workspace_after_path_replacement() {
    let dir = tempfile::tempdir().unwrap();
    let profile = private_test_profile(&dir);
    let (path, owner) = MacGrokWorkspace::create(&profile, Uuid::new_v4()).unwrap();
    let moved = path.with_file_name("actual-owned-directory");
    fs::rename(&path, &moved).unwrap();
    let outside = dir.path().join("unrelated");
    fs::create_dir(&outside).unwrap();
    std::os::unix::fs::symlink(&outside, &path).unwrap();

    let work = owner.prepare(b"config contents").unwrap();
    owner
        .write_payload("freely.md", b"private instructions")
        .unwrap();
    assert_eq!(
        fs::read(moved.join("home/config.toml")).unwrap(),
        b"config contents"
    );
    assert_eq!(
        fs::read(moved.join("freely.md")).unwrap(),
        b"private instructions"
    );
    assert_eq!(
        work.metadata().unwrap().ino(),
        fs::metadata(moved.join("work")).unwrap().ino()
    );
    assert!(fs::read_dir(&outside).unwrap().next().is_none());

    let outside_file = outside.join("personal.json");
    fs::write(&outside_file, b"unrelated data").unwrap();
    std::os::unix::fs::symlink(&outside_file, moved.join("prompt.json")).unwrap();
    assert!(owner
        .write_payload("prompt.json", b"private request")
        .is_err());
    assert_eq!(fs::read(outside_file).unwrap(), b"unrelated data");
}

#[test]
fn recovery_preserves_replaced_uuid_across_an_interrupted_explicit_reset() {
    let dir = tempfile::tempdir().unwrap();
    let profile = private_test_profile(&dir);
    let (owner, workspace, runs, quarantine) = quarantine_fixture(&profile);
    let id = owner.id;
    let name = CString::new(id.to_string()).unwrap();
    let receipt = owner.receipt.path.clone();
    fs::write(workspace.join("prompt.json"), b"prior private payload").unwrap();
    rename_exclusive(&runs, &name, &quarantine, &name).unwrap();
    let legacy_runs = profile.join("GrokRuns");
    let legacy = legacy_runs.join(Uuid::new_v4().to_string());
    fs::create_dir_all(legacy.join("work")).unwrap();
    fs::write(legacy.join("work/cache.json"), b"legacy data").unwrap();
    let prior_id = Uuid::new_v4();
    let prior = legacy_runs.join(prior_id.to_string());
    DirBuilder::new().mode(0o700).create(&prior).unwrap();
    fs::write(prior.join("personal.json"), b"earlier marked data").unwrap();
    let prior_identity = WorkspaceIdentity::read(&fs::symlink_metadata(&prior).unwrap()).unwrap();
    MacGrokReceipt::create(prior_identity.receipt_path(
        &profile.join(RECEIPT_DIRECTORY),
        prior_id,
        LEGACY_WORKSPACE_PREFIX,
    ))
    .unwrap();
    drop(owner);

    let first_reset = mac_grok_cleanup_exclusions(&profile).unwrap().unwrap();
    assert_eq!(first_reset, [prior_id]);
    drop(first_reset); // The first cleanup stops before applying its plan.
    assert!(!receipt.exists());
    assert!(!profile
        .join(RECEIPT_DIRECTORY)
        .join(QUARANTINE_DIRECTORY)
        .join(id.to_string())
        .exists());
    // The name was vacant when the receipt was removed.
    DirBuilder::new().mode(0o700).create(&workspace).unwrap();
    fs::write(workspace.join("personal.json"), b"replacement").unwrap();
    let retry = mac_grok_cleanup_exclusions(&profile).unwrap().unwrap();
    assert_eq!(retry, [prior_id]);
    freely_storage::validate_desktop_cleanup_files_excluding_grok_runs(&profile, &retry).unwrap();
    freely_storage::clear_desktop_files_excluding_grok_runs(&profile, &retry).unwrap();
    assert_eq!(
        fs::read(workspace.join("personal.json")).unwrap(),
        b"replacement"
    );
    assert_eq!(
        fs::read(prior.join("personal.json")).unwrap(),
        b"earlier marked data"
    );
    assert!(!legacy.join("work/cache.json").exists());
}

#[test]
fn mismatched_move_is_restored_only_without_clobbering() {
    for occupied in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let profile = private_test_profile(&dir);
        let (owner, workspace, runs, quarantine) = quarantine_fixture(&profile);
        let name = CString::new(owner.id.to_string()).unwrap();
        let original = workspace.with_file_name("moved-original");
        fs::rename(&workspace, &original).unwrap();
        DirBuilder::new().mode(0o700).create(&workspace).unwrap();
        fs::write(workspace.join("personal.txt"), b"raced replacement").unwrap();
        // Model a replacement between validating the original and rename.
        rename_exclusive(&runs, &name, &quarantine, &name).unwrap();
        if occupied {
            DirBuilder::new().mode(0o700).create(&workspace).unwrap();
            fs::write(workspace.join("new.txt"), b"new racing path").unwrap();
        }

        assert!(!owner.identity.remove(&profile, owner.id).unwrap());
        assert!(original.is_dir());
        if occupied {
            let staged = profile
                .join(RECEIPT_DIRECTORY)
                .join(QUARANTINE_DIRECTORY)
                .join(owner.id.to_string());
            assert!(staged.join("personal.txt").is_file());
            assert!(workspace.join("new.txt").is_file());
        } else {
            assert!(workspace.join("personal.txt").is_file());
        }
    }
}

#[test]
fn removal_uses_the_verified_open_directory_after_rename() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("candidate");
    let moved = root.path().join("moved");
    DirBuilder::new().mode(0o700).create(&path).unwrap();
    fs::write(path.join("prompt.json"), b"private test payload").unwrap();
    let owned = open_directory(&path).unwrap();
    let device = owned.metadata().unwrap().dev();
    fs::rename(&path, &moved).unwrap();
    DirBuilder::new().mode(0o700).create(&path).unwrap();
    fs::write(path.join("personal.txt"), b"preserve").unwrap();
    clear_directory(&owned, device).unwrap();
    assert!(!moved.join("prompt.json").exists());
    assert!(path.join("personal.txt").is_file());
}

#[test]
fn recovery_reclaims_only_retired_and_still_owned_workspaces() {
    let directory = tempfile::tempdir().unwrap();
    let profile = private_test_profile(&directory);
    let runs = managed_workspace_root(&profile);
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&runs)
        .unwrap();
    let make_workspace = || {
        let id = Uuid::new_v4();
        let path = runs.join(id.to_string());
        DirBuilder::new().mode(0o700).create(&path).unwrap();
        (id, path)
    };

    let owned_id = Uuid::new_v4();
    let (owned, _) = MacGrokWorkspace::create(&profile, owned_id).unwrap();
    fs::write(owned.join("prompt.json"), b"private test payload").unwrap();
    let (staged, _) = MacGrokWorkspace::create(&profile, Uuid::new_v4()).unwrap();
    fs::write(staged.join("freely.md"), b"staged before launch").unwrap();
    let (_, legacy) = make_workspace();
    fs::write(legacy.join("freely.md"), b"unmarked").unwrap();
    std::os::unix::fs::symlink(&legacy, owned.join("outside")).unwrap();

    let (replaced, _) = MacGrokWorkspace::create(&profile, Uuid::new_v4()).unwrap();
    let moved = runs.join("moved");
    fs::rename(&replaced, moved).unwrap();
    DirBuilder::new().mode(0o700).create(&replaced).unwrap();
    fs::write(replaced.join("personal.txt"), b"preserve").unwrap();

    let (symlink, _) = MacGrokWorkspace::create(&profile, Uuid::new_v4()).unwrap();
    fs::remove_dir(&symlink).unwrap();
    std::os::unix::fs::symlink(&legacy, &symlink).unwrap();

    let root = profile.join(RECEIPT_DIRECTORY);
    let boot = Uuid::new_v4();
    MacGrokReceipt::create(root.join(format!("{RECEIPT_PREFIX}{boot}.42.{owned_id}"))).unwrap();
    assert!(
        reclaim_retired_workspaces(&profile, &root, boot, |_| Ok(true))
            .unwrap()
            .is_none()
    );
    assert!(owned.join("prompt.json").is_file());
    assert!(staged.join("freely.md").is_file());
    let excluded = reclaim_retired_workspaces(&profile, &root, boot, |_| Ok(false))
        .unwrap()
        .unwrap();
    assert!(excluded.is_empty());
    assert!(!owned.exists());
    assert!(!staged.exists());
    assert!(legacy.join("freely.md").is_file());
    assert!(replaced.join("personal.txt").is_file());
    assert!(fs::symlink_metadata(symlink).unwrap().is_symlink());
}

#[test]
fn receipt_names_only_accept_unambiguous_group_ids() {
    let boot = Uuid::new_v4();
    let ticket = Uuid::new_v4();
    let name = format!("{RECEIPT_PREFIX}{boot}.42.{ticket}");
    assert_eq!(parse_receipt(OsStr::new(&name)).unwrap(), Some((boot, 42)));
    assert_eq!(parse_receipt(OsStr::new(".DS_Store")).unwrap(), None);
    for group in ["0", "1", "-4", "+42", "042", "4000000000"] {
        let invalid = format!("{RECEIPT_PREFIX}{boot}.{group}.{ticket}");
        assert!(parse_receipt(OsStr::new(&invalid)).is_err());
    }
}

#[test]
fn scans_only_probe_current_boot_and_preserve_live_receipts() {
    let root = tempfile::tempdir().unwrap();
    let boot = Uuid::new_v4();
    let records = [(boot, 42), (Uuid::new_v4(), 71)];
    for (owner, group) in records {
        let path = root.path().join(format!(
            "{RECEIPT_PREFIX}{owner}.{group}.{}",
            Uuid::new_v4()
        ));
        OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(path)
            .unwrap();
    }
    for live in [true, false] {
        let mut probes = Vec::new();
        let clear = receipts_clear(root.path(), boot, |group| {
            probes.push(group);
            Ok(live)
        })
        .unwrap();
        assert_eq!(clear, !live);
        assert_eq!(probes, [42]);
    }
    assert_eq!(fs::read_dir(root.path()).unwrap().count(), 0);
}

#[test]
fn scan_rejects_an_unsafe_current_boot_candidate() {
    let root = tempfile::tempdir().unwrap();
    let boot = Uuid::new_v4();
    let path = root
        .path()
        .join(format!("{RECEIPT_PREFIX}{boot}.42.{}", Uuid::new_v4()));
    std::os::unix::fs::symlink("unrelated-file", &path).unwrap();
    let result = receipts_clear(root.path(), boot, |_| panic!("unverified process group"));
    assert_eq!(result.unwrap_err().kind(), io::ErrorKind::InvalidData);
    assert!(fs::symlink_metadata(path).unwrap().file_type().is_symlink());
}
