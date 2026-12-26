#![cfg(feature = "distribution")]

use notetaker_runtime::bundle::{
    BundleManifest, MANIFEST_FILE, export_model_bundle, import_model_bundle, verify_models_dir,
};
use std::{fs, path::Path};
use tempfile::tempdir;

fn models(root: &Path) {
    fs::create_dir_all(root.join("custom")).unwrap();
    fs::write(root.join("custom/model.onnx"), vec![17u8; 150_000]).unwrap();
    fs::write(root.join("токены.txt"), b"abc").unwrap();
}

fn write_manifest(root: &Path, manifest: &BundleManifest) {
    fs::write(
        root.join(MANIFEST_FILE),
        serde_json::to_vec(manifest).unwrap(),
    )
    .unwrap();
}

#[test]
fn round_trip_verifies_bytes_and_skips_downloader_state() {
    let tmp = tempdir().unwrap();
    let source = tmp.path().join("source");
    let bundle = tmp.path().join("offline");
    let target = tmp.path().join("new/models");
    models(&source);
    fs::write(source.join(".custom.lock"), []).unwrap();
    fs::write(source.join(".custom-model.part"), b"partial").unwrap();
    fs::create_dir(source.join(".custom.staging")).unwrap();
    fs::write(source.join(".custom.staging/other"), b"other").unwrap();
    let manifest = export_model_bundle(&source, &bundle, false).unwrap();
    assert_eq!(manifest.schema_version, 1);
    assert_eq!(manifest.files.len(), 2);
    assert_eq!(manifest.files[1].rel_path, "токены.txt");
    assert_eq!(manifest.files[1].size_bytes, 3);
    assert_eq!(
        manifest.files[1].sha256,
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_eq!(
        BundleManifest::read(&bundle.join(MANIFEST_FILE)).unwrap(),
        manifest
    );
    assert!(!bundle.join(".custom.lock").exists());
    for path in [&source, &bundle] {
        let report = verify_models_dir(path, Some(&manifest)).unwrap();
        report.ensure_valid().unwrap();
        assert_eq!(report.verified, ["custom/model.onnx", "токены.txt"]);
        assert_eq!(report.total_bytes, 150_003);
    }
    let imported = import_model_bundle(&bundle, &target, false).unwrap();
    assert_eq!(imported.imported, 2);
    assert_eq!(imported.total_bytes, 150_003);
    assert!(!target.join(MANIFEST_FILE).exists());
    verify_models_dir(&target, Some(&manifest))
        .unwrap()
        .ensure_valid()
        .unwrap();
    for file in &manifest.files {
        assert_eq!(
            fs::read(source.join(&file.rel_path)).unwrap(),
            fs::read(target.join(&file.rel_path)).unwrap()
        );
    }
}

#[test]
fn same_length_corruption_prevents_even_creating_target() {
    let tmp = tempdir().unwrap();
    let source = tmp.path().join("src");
    let bundle = tmp.path().join("bundle");
    let target = tmp.path().join("dest");
    models(&source);
    export_model_bundle(&source, &bundle, false).unwrap();
    fs::write(bundle.join("токены.txt"), b"abd").unwrap();
    let error = import_model_bundle(&bundle, &target, true).unwrap_err();
    assert!(error.to_string().contains("токены.txt"));
    assert!(!target.exists());
}

#[test]
fn bundle_cannot_hide_extra_files_as_downloader_state() {
    let tmp = tempdir().unwrap();
    let src = tmp.path().join("source");
    let bundle = tmp.path().join("bundle");
    let dest = tmp.path().join("target");
    models(&src);
    export_model_bundle(&src, &bundle, false).unwrap();
    fs::write(bundle.join(".custom.part"), b"extra").unwrap();
    assert!(import_model_bundle(&bundle, &dest, true).is_err());
    assert!(!dest.exists());
}

#[test]
fn reports_all_missing_corrupt_and_extra_files_without_replacing_installed_models() {
    let source = tempdir().unwrap();
    let bundle = tempdir().unwrap();
    let target = tempdir().unwrap();
    models(source.path());
    let manifest = export_model_bundle(source.path(), bundle.path(), false).unwrap();
    fs::write(target.path().join("токены.txt"), b"old").unwrap();
    fs::remove_file(bundle.path().join("custom/model.onnx")).unwrap();
    fs::write(bundle.path().join("токены.txt"), b"def").unwrap();
    fs::write(bundle.path().join("extra"), b"unexpected").unwrap();
    let report = verify_models_dir(bundle.path(), Some(&manifest)).unwrap();
    assert_eq!(report.missing, ["custom/model.onnx"]);
    assert_eq!(report.mismatched, ["токены.txt"]);
    assert_eq!(report.unexpected, ["extra"]);
    let error = import_model_bundle(bundle.path(), target.path(), true)
        .unwrap_err()
        .to_string();
    for name in ["custom/model.onnx", "токены.txt", "extra"] {
        assert!(error.contains(name), "{error}");
    }
    assert_eq!(fs::read(target.path().join("токены.txt")).unwrap(), b"old");
    assert_eq!(fs::read_dir(target.path()).unwrap().count(), 1);
}

#[test]
fn rejects_nonportable_paths_duplicate_entries_and_unsupported_schemas() {
    let source = tempdir().unwrap();
    let bundle = tempdir().unwrap();
    let dest = source.path().join("dest");
    models(source.path());
    let manifest = export_model_bundle(source.path(), bundle.path(), false).unwrap();
    for path in [
        "../evil",
        "/tmp/evil",
        "/absolute",
        "m/../file",
        "m/./file",
        "m//file",
        "a/",
        "",
        ".",
        "..",
        r"C:\evil",
        r"..\evil",
        "x:stream",
        "NUL.dat",
        "foo. ",
        MANIFEST_FILE,
        "ТОКЕНЫ.txt",
    ] {
        let mut tampered = manifest.clone();
        tampered.files[0].rel_path = path.into();
        write_manifest(bundle.path(), &tampered);
        assert!(
            BundleManifest::read(&bundle.path().join(MANIFEST_FILE)).is_err(),
            "{path:?}"
        );
        assert!(import_model_bundle(bundle.path(), &dest, true).is_err());
        assert!(!dest.exists());
    }
    let mut tampered = manifest.clone();
    tampered.files.push(manifest.files[0].clone());
    write_manifest(bundle.path(), &tampered);
    assert!(import_model_bundle(bundle.path(), &dest, true).is_err());
    let mut tampered = manifest;
    tampered.schema_version += 1;
    write_manifest(bundle.path(), &tampered);
    assert!(import_model_bundle(bundle.path(), &dest, true).is_err());
    assert!(!dest.exists());
}

#[test]
fn overwrite_is_explicit_for_both_directions_and_preflights_all_destinations() {
    let source = tempdir().unwrap();
    let bundle = tempdir().unwrap();
    let target = tempdir().unwrap();
    models(source.path());
    export_model_bundle(source.path(), bundle.path(), false).unwrap();
    fs::write(source.path().join("токены.txt"), b"changed").unwrap();
    assert!(export_model_bundle(source.path(), bundle.path(), false).is_err());
    assert_eq!(fs::read(bundle.path().join("токены.txt")).unwrap(), b"abc");
    export_model_bundle(source.path(), bundle.path(), true).unwrap();
    fs::write(target.path().join("токены.txt"), b"old").unwrap();
    assert!(import_model_bundle(bundle.path(), target.path(), false).is_err());
    assert!(!target.path().join("custom").exists());
    assert_eq!(fs::read(target.path().join("токены.txt")).unwrap(), b"old");
    import_model_bundle(bundle.path(), target.path(), true).unwrap();
    assert_eq!(
        fs::read(target.path().join("токены.txt")).unwrap(),
        b"changed"
    );
}

#[test]
fn rejects_overlapping_directories_in_both_directions() {
    let tmp = tempdir().unwrap();
    let src = tmp.path().join("src");
    let bundle = tmp.path().join("bundle");
    models(&src);
    for target in [
        src.clone(),
        src.join("sub/deep"),
        tmp.path().to_owned(),
        src.join("custom/../sub"),
    ] {
        assert!(export_model_bundle(&src, &target, true).is_err());
    }
    assert!(!src.join("sub").exists());
    export_model_bundle(&src, &bundle, false).unwrap();
    for target in [bundle.clone(), bundle.join("sub"), tmp.path().to_owned()] {
        assert!(import_model_bundle(&bundle, &target, true).is_err());
    }
}

#[test]
fn manifest_cannot_override_builtin_checksums() {
    let source = tempdir().unwrap();
    let bundle = tempdir().unwrap();
    let target = tempdir().unwrap();
    models(source.path());
    let mut manifest = export_model_bundle(source.path(), bundle.path(), false).unwrap();
    let pinned = "gigaam-v3/tokens.txt";
    fs::create_dir(bundle.path().join("gigaam-v3")).unwrap();
    fs::rename(bundle.path().join("токены.txt"), bundle.path().join(pinned)).unwrap();
    manifest.files[1].rel_path = pinned.into();
    write_manifest(bundle.path(), &manifest);
    for reference in [None, Some(&manifest)] {
        let report = verify_models_dir(bundle.path(), reference).unwrap();
        assert_eq!(report.mismatched, [pinned]);
        assert!(
            report
                .missing
                .iter()
                .any(|path| path == "gigaam-v3/decoder.onnx")
        );
    }
    assert!(import_model_bundle(bundle.path(), target.path(), true).is_err());
    assert!(export_model_bundle(bundle.path(), target.path(), true).is_err());
    assert!(!target.path().join(MANIFEST_FILE).exists());
}

#[cfg(unix)]
#[test]
fn rejects_symlinks_in_sources_destinations_and_manifest() {
    use std::os::unix::fs::symlink;
    let tmp = tempdir().unwrap();
    let src = tmp.path().join("source");
    let bundle = tmp.path().join("bundle");
    let target = tmp.path().join("target");
    let outside = tmp.path().join("outside");
    models(&src);
    fs::create_dir(&outside).unwrap();
    fs::create_dir(&target).unwrap();
    export_model_bundle(&src, &bundle, false).unwrap();
    symlink(&outside, target.join("custom")).unwrap();
    assert!(import_model_bundle(&bundle, &target, true).is_err());
    assert!(export_model_bundle(&src, &target, true).is_err());
    assert!(!outside.join("model.onnx").exists());
    symlink(&outside, src.join("link")).unwrap();
    assert!(verify_models_dir(&src, None).is_err());
    assert!(export_model_bundle(&src, &bundle, true).is_err());
    let tokens = bundle.join("токены.txt");
    fs::remove_file(&tokens).unwrap();
    symlink(src.join("токены.txt"), &tokens).unwrap();
    assert!(import_model_bundle(&bundle, &outside, false).is_err());
    fs::remove_file(&tokens).unwrap();
    fs::write(tokens, b"abc").unwrap();
    let manifest = bundle.join(MANIFEST_FILE);
    fs::rename(&manifest, tmp.path().join("real.json")).unwrap();
    symlink(tmp.path().join("real.json"), manifest).unwrap();
    assert!(import_model_bundle(&bundle, &outside, false).is_err());
    assert_eq!(fs::read_dir(outside).unwrap().count(), 0);
}

#[cfg(unix)]
#[test]
fn preserves_execute_permission_without_privileged_mode_bits() {
    use std::os::unix::fs::PermissionsExt;
    let src = tempdir().unwrap();
    let bundle = tempdir().unwrap();
    let dest = tempdir().unwrap();
    let program = src.path().join("server");
    fs::write(&program, b"executable").unwrap();
    fs::set_permissions(program, fs::Permissions::from_mode(0o4755)).unwrap();
    export_model_bundle(src.path(), bundle.path(), false).unwrap();
    import_model_bundle(bundle.path(), dest.path(), false).unwrap();
    let mode = fs::metadata(dest.path().join("server"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o7100, 0o100);
}
