pub mod github;
pub mod models;
pub mod pack;
pub mod scanner;
pub mod tools;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{ExportFormat, Receipt};
    use crate::pack::{export_vstpack, export_vstpack_with_options, inspect_vstpack_full, merge_vstpacks, restore_vstpack};
    use crate::scanner::{detect_wine_prefix, format_size, load_all_receipts, scan_installed_plugins};
    use crate::tools::{
        add_host_block, atomic_write_json, diff_prefix_snapshot, read_hosts_entries,
        remove_host_block, safe_remove_path, take_prefix_snapshot,
    };
    use std::fs;
    use std::path::Path;

    #[test]
    fn test_format_size() {
        assert_eq!(format_size(512), "512 B");
        assert_eq!(format_size(2048), "2 KB");
        assert_eq!(format_size(5 * 1024 * 1024), "5.0 MB");
        assert_eq!(format_size(2 * 1024 * 1024 * 1024), "2.00 GB");
    }

    #[test]
    fn test_atomic_write_and_safe_remove() {
        let dir = std::env::temp_dir().join(format!("instr_test_{}", std::process::id()));
        let file = dir.join("receipt.json");
        let r = Receipt {
            installer: String::from("TestPlugin.vst3"),
            installed_at: serde_json::json!(123456),
            new_files: vec![String::from("C:/Program Files/Common Files/VST3/Test.vst3")],
            reg_lines_count: 0,
            reg_diff: Vec::new(),
            source_repo: None,
            source_updated_at: None,
        };
        atomic_write_json(&file, &r).unwrap();
        assert!(file.exists());
        safe_remove_path(&dir).unwrap();
        assert!(!dir.exists());
    }

    #[test]
    fn test_scan_export_inspect_merge_roundtrip() {
        let dir = std::env::temp_dir().join(format!("instr_scan_{}", std::process::id()));
        let vst3 = dir.join("drive_c/Program Files/Common Files/VST3/FabFilter");
        fs::create_dir_all(&vst3).unwrap();
        fs::write(vst3.join("Pro-Q 3.vst3"), b"dummy-vst3").unwrap();

        let products = scan_installed_plugins(&dir);
        assert_eq!(products.len(), 1);
        assert_eq!(products[0].vendor, "FabFilter");
        assert!(products[0].formats.contains("VST3"));

        let vst2 = dir.join("drive_c/Program Files/VSTPlugins");
        fs::create_dir_all(&vst2).unwrap();
        fs::write(vst2.join("sqlite.dll"), b"not-a-vst").unwrap();
        let products_after = scan_installed_plugins(&dir);
        assert_eq!(products_after.len(), 1);

        let pack1 = dir.join("test1.vstpack");
        export_vstpack(&dir, &products, &pack1).unwrap();
        let inspected = inspect_vstpack_full(&pack1).unwrap();
        assert_eq!(inspected.manifest.products.len(), 1);
        assert_eq!(inspected.manifest.products[0].name, "Pro-Q 3");
        assert!(inspected
            .files
            .iter()
            .any(|(n, _, _)| n == "install_windows.bat"));
        assert!(inspected
            .files
            .iter()
            .any(|(n, _, _)| n == "install_linux.sh"));

        let pack_zst = dir.join("test.vstpack.zst");
        export_vstpack(&dir, &products, &pack_zst).unwrap();
        let inspected_zst = inspect_vstpack_full(&pack_zst).unwrap();
        assert_eq!(inspected_zst.manifest.products.len(), 1);

        let merged = dir.join("merged.vstpack");
        let count = merge_vstpacks(&[pack1, pack_zst], &merged).unwrap();
        assert_eq!(count, 2);

        safe_remove_path(&dir).unwrap();
    }

    #[test]
    fn test_hosts_and_dna_snapshot() {
        let dir = std::env::temp_dir().join(format!("instr_tools_{}", std::process::id()));
        fs::create_dir_all(dir.join("drive_c")).unwrap();

        add_host_block(&dir, "example.com").unwrap();
        let entries = read_hosts_entries(&dir);
        assert_eq!(entries, vec!["0.0.0.0 example.com"]);
        remove_host_block(&dir, "0.0.0.0 example.com").unwrap();
        assert!(read_hosts_entries(&dir).is_empty());

        let snap = take_prefix_snapshot(&dir);
        fs::write(dir.join("drive_c/license.dat"), b"key").unwrap();
        let (files, _reg) = diff_prefix_snapshot(&dir, &snap);
        assert_eq!(files.len(), 1);
        crate::tools::inject_manual_dna(&dir, "TestSynth", vec![files[0].0.clone()], vec![]).unwrap();
        crate::tools::inject_manual_dna(&dir, "TestSynth", vec![files[0].0.clone()], vec![]).unwrap();
        let tracker_files: Vec<_> = fs::read_dir(dir.join(".vst_tracker"))
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("testsynth_manual_")
            })
            .collect();
        assert_eq!(tracker_files.len(), 2);

        safe_remove_path(&dir).unwrap();
    }

    #[test]
    fn test_agnostic_relpath_and_snapshot_ignore() {
        use crate::tools::{should_ignore_snapshot_path, to_agnostic_relpath};
        assert_eq!(
            to_agnostic_relpath("users/kes/AppData/Roaming/Synth/preset.fxp"),
            "users/User/AppData/Roaming/Synth/preset.fxp"
        );
        assert_eq!(
            to_agnostic_relpath("users/Public/Documents/preset.fxp"),
            "users/Public/Documents/preset.fxp"
        );
        assert_eq!(
            to_agnostic_relpath("Program Files/Common Files/VST3/Test.vst3"),
            "Program Files/Common Files/VST3/Test.vst3"
        );
        assert!(should_ignore_snapshot_path(Path::new("/prefix/drive_c/tmp/foo.tmp")));
        assert!(should_ignore_snapshot_path(Path::new("/prefix/drive_c/users/kes/INetCache/a")));
        assert!(!should_ignore_snapshot_path(Path::new("/prefix/drive_c/Program Files/VSTPlugins/a.dll")));
    }

    #[test]
    fn test_detect_installer_and_registry_extract() {
        use crate::tools::{detect_installer_type, extract_wine_registry_keys, InstallerKind};
        let dir = std::env::temp_dir().join(format!("instr_reg_ext_{}", std::process::id()));
        fs::create_dir_all(dir.join("drive_c/users/kes")).unwrap();

        let inno = dir.join("inno.exe");
        fs::write(&inno, b"MZ...Inno Setup...").unwrap();
        assert_eq!(detect_installer_type(&inno), InstallerKind::Inno);
        assert!(InstallerKind::Inno.silent_args().contains(&"/VERYSILENT"));

        let nsis = dir.join("nsis.exe");
        fs::write(&nsis, b"MZ...Nullsoft Install System...").unwrap();
        assert_eq!(detect_installer_type(&nsis), InstallerKind::Nsis);
        assert_eq!(InstallerKind::Nsis.silent_args(), &["/S"]);

        let is_exe = dir.join("is.exe");
        fs::write(&is_exe, b"MZ...InstallShield...").unwrap();
        assert_eq!(detect_installer_type(&is_exe), InstallerKind::InstallShield);

        fs::write(
            dir.join("user.reg"),
            "[Software\\\\FabFilter\\\\Pro-Q 3]\n\"Path\"=\"C:\\\\users\\\\kes\\\\AppData\\\\caf\\xc3\\xa9\"\n[Software\\\\Microsoft\\\\Windows]\n\"Skip\"=\"1\"\n",
        )
        .unwrap();
        let reg_out = extract_wine_registry_keys(
            &dir,
            &[String::from("software\\fabfilter")],
            &[],
        );
        assert!(reg_out.contains("Windows Registry Editor Version 5.00"));
        assert!(reg_out.contains("[HKEY_CURRENT_USER\\Software\\FabFilter\\Pro-Q 3]"));
        assert!(reg_out.contains("users\\\\User\\\\AppData"));
        assert!(reg_out.contains("café"));
        assert!(!reg_out.contains("Microsoft\\Windows"));

        safe_remove_path(&dir).unwrap();
    }

    #[test]
    fn test_vstpack_roundtrip_receipt_files_user_remap_and_utf16_reg() {
        use crate::tools::{decode_reg_bytes, patch_reg_user_placeholder};
        let src_prefix = std::env::temp_dir().join(format!("instr_rt_src_{}", std::process::id()));
        let dst_prefix = std::env::temp_dir().join(format!("instr_rt_dst_{}", std::process::id()));
        let vst3 = src_prefix.join("drive_c/Program Files/Common Files/VST3/Acme");
        let preset_dir = src_prefix.join("drive_c/users/alice/AppData/Roaming/Acme/MySynth");
        fs::create_dir_all(&vst3).unwrap();
        fs::create_dir_all(&preset_dir).unwrap();
        fs::create_dir_all(dst_prefix.join("drive_c/users/bob")).unwrap();

        let bin = vst3.join("MySynth.vst3");
        let preset = preset_dir.join("init.fxp");
        fs::write(&bin, b"vst3-bin").unwrap();
        fs::write(&preset, b"preset-data").unwrap();
        fs::write(
            src_prefix.join("user.reg"),
            "[Software\\\\Acme\\\\MySynth]\n\"Data\"=\"C:\\\\users\\\\alice\\\\AppData\\\\Roaming\"\n\"#time\"=123\n",
        )
        .unwrap();

        let receipt = Receipt {
            installer: String::from("MySynth_Setup.exe"),
            installed_at: serde_json::json!(1),
            new_files: vec![
                bin.to_string_lossy().to_string(),
                preset.to_string_lossy().to_string(),
            ],
            reg_lines_count: 0,
            reg_diff: Vec::new(),
            source_repo: None,
            source_updated_at: None,
        };
        atomic_write_json(&src_prefix.join(".vst_tracker/mysynth.json"), &receipt).unwrap();

        let products = scan_installed_plugins(&src_prefix);
        assert_eq!(products.len(), 1);

        let pack_path = src_prefix.join("mysynth.vstpack");
        export_vstpack(&src_prefix, &products, &pack_path).unwrap();

        // Inspect should find agnostic user path, preset from receipt, UTF-16LE registry, and README
        let info = inspect_vstpack_full(&pack_path).unwrap();
        let names: Vec<&str> = info.files.iter().map(|f| f.0.as_str()).collect();
        assert!(names.contains(&"drive_c/users/User/AppData/Roaming/Acme/MySynth/init.fxp"));
        assert!(names.contains(&"README.md"));
        assert!(info.reg_lines.iter().any(|l| l.contains("HKEY_CURRENT_USER\\Software\\Acme\\MySynth")));
        assert!(info.reg_lines.iter().any(|l| l.contains("users\\\\User\\\\AppData")));

        // Verify raw registry.reg starts with UTF-16LE BOM
        let zf = fs::File::open(&pack_path).unwrap();
        let mut za = zip::ZipArchive::new(zf).unwrap();
        let mut reg_entry = za.by_name("registry.reg").unwrap();
        let mut reg_raw = Vec::new();
        std::io::Read::read_to_end(&mut reg_entry, &mut reg_raw).unwrap();
        assert!(reg_raw.starts_with(&[0xFF, 0xFE]));
        let decoded = decode_reg_bytes(&reg_raw);
        let patched = patch_reg_user_placeholder(&decoded, "bob");
        assert!(patched.contains("users\\\\bob\\\\AppData"));

        // Restore into dst_prefix should remap User -> bob
        let count = restore_vstpack(&pack_path, &dst_prefix).unwrap();
        assert_eq!(count, 2);
        assert!(dst_prefix
            .join("drive_c/users/bob/AppData/Roaming/Acme/MySynth/init.fxp")
            .exists());
        assert!(!dst_prefix.join("drive_c/users/User").exists());

        safe_remove_path(&src_prefix).unwrap();
        safe_remove_path(&dst_prefix).unwrap();
    }

    #[test]
    fn test_snapshot_diff_mtime_and_valid_reg_sections() {
        let dir = std::env::temp_dir().join(format!("instr_snap_reg_{}", std::process::id()));
        fs::create_dir_all(dir.join("drive_c/users/alice")).unwrap();
        let f = dir.join("drive_c/users/alice/lic.dat");
        fs::write(&f, b"aaaa").unwrap();
        fs::write(
            dir.join("user.reg"),
            "[Software\\\\Acme]\n\"Old\"=\"1\"\n\"#time\"=100\n",
        )
        .unwrap();

        let snap = take_prefix_snapshot(&dir);
        std::thread::sleep(std::time::Duration::from_millis(20));
        // Same size (4 bytes), different mtime
        fs::write(&f, b"bbbb").unwrap();
        fs::write(
            dir.join("user.reg"),
            "[Software\\\\Acme]\n\"Old\"=\"1\"\n\"New\"=\"2\"\n\"#time\"=200\n",
        )
        .unwrap();

        let (files, reg) = diff_prefix_snapshot(&dir, &snap);
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].1, "Modificado");
        let reg_lines: Vec<&str> = reg.iter().map(|r| r.0.as_str()).collect();
        assert!(reg_lines.contains(&"[HKEY_CURRENT_USER\\Software\\Acme]"));
        assert!(reg_lines.contains(&"\"New\"=\"2\""));
        assert!(!reg_lines.iter().any(|l| l.contains("#time")));
        assert!(!reg_lines.iter().any(|l| l.starts_with("user.reg:")));

        safe_remove_path(&dir).unwrap();
    }

    #[test]
    fn test_merge_vstpacks_merges_registry_and_bat_cd() {
        let dir = std::env::temp_dir().join(format!("instr_merge_reg_{}", std::process::id()));
        let make_pack = |name: &str, reg_sec: &str, out: &Path| {
            let pfx = dir.join(name);
            let vst3 = pfx.join("drive_c/Program Files/Common Files/VST3").join(name);
            fs::create_dir_all(&vst3).unwrap();
            let bin = vst3.join(format!("{}.vst3", name));
            fs::write(&bin, name.as_bytes()).unwrap();
            fs::write(
                pfx.join("user.reg"),
                format!("[Software\\\\{}]\n\"Key\"=\"{}\"\n", reg_sec, name),
            )
            .unwrap();
            let prods = scan_installed_plugins(&pfx);
            export_vstpack(&pfx, &prods, out).unwrap();
        };
        let p1 = dir.join("p1.vstpack");
        let p2 = dir.join("p2.vstpack");
        make_pack("Alpha", "Alpha", &p1);
        make_pack("Beta", "Beta", &p2);

        let merged = dir.join("merged.vstpack");
        assert_eq!(merge_vstpacks(&[p1, p2], &merged).unwrap(), 2);

        let info = inspect_vstpack_full(&merged).unwrap();
        assert!(info.reg_lines.iter().any(|l| l.contains("Software\\Alpha")));
        assert!(info.reg_lines.iter().any(|l| l.contains("Software\\Beta")));
        let header_count = info
            .reg_lines
            .iter()
            .filter(|l| l.contains("Windows Registry Editor"))
            .count();
        assert_eq!(header_count, 1);

        let mut za = zip::ZipArchive::new(fs::File::open(&merged).unwrap()).unwrap();
        let mut bat = String::new();
        std::io::Read::read_to_string(&mut za.by_name("install_windows.bat").unwrap(), &mut bat)
            .unwrap();
        assert!(bat.contains("cd /d \"%~dp0\""));

        // Restore merged multi-product pack should emit one receipt per product
        let dst = dir.join("dst");
        fs::create_dir_all(dst.join("drive_c/users/bob")).unwrap();
        restore_vstpack(&merged, &dst).unwrap();
        let receipts = load_all_receipts(&dst);
        assert_eq!(receipts.len(), 2);

        safe_remove_path(&dir).unwrap();
    }

    #[test]
    fn test_github_catalog_serialization_and_streaming_roundtrip() {
        let cat = github::GhCatalog {
            entries: vec![github::GhCatalogEntry {
                name: String::from("Serum 2"),
                vendor: String::from("Xfer Records"),
                version: String::from("2.0"),
                formats: vec![String::from("VST3")],
                asset_name: String::from("serum_2.vstpack.zst"),
                size_bytes: 123456,
                updated_at: 42,
                parts: Vec::new(),
                is_bundle: false,
                included_plugins: Vec::new(),
            }],
            ..Default::default()
        };
        let json = serde_json::to_string(&cat).unwrap();
        let parsed: github::GhCatalog = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.format, "instrumentarium-vault-1.0");
        assert_eq!(parsed.entries.len(), 1);
        assert_eq!(parsed.entries[0].asset_name, "serum_2.vstpack.zst");

        // Validate streaming Zstd3 export/inspect/restore roundtrip
        let dir = std::env::temp_dir().join(format!("instr_stream_zst_{}", std::process::id()));
        let src = dir.join("src");
        let dst = dir.join("dst");
        let vst3 = src.join("drive_c/Program Files/Common Files/VST3/Xfer");
        fs::create_dir_all(&vst3).unwrap();
        fs::create_dir_all(dst.join("drive_c/users/alice")).unwrap();
        let bin = vst3.join("StreamSynth.vst3");
        fs::write(&bin, vec![0x5Au8; 64 * 1024]).unwrap();

        let prods = scan_installed_plugins(&src);
        let zst_path = dir.join("streamsynth.vstpack.zst");
        export_vstpack_with_options(&src, &prods, &zst_path, ExportFormat::Zstd3).unwrap();
        let inspected = inspect_vstpack_full(&zst_path).unwrap();
        assert_eq!(inspected.manifest.products.len(), 1);
        let restored = restore_vstpack(&zst_path, &dst).unwrap();
        assert_eq!(restored, 1);
        let restored_bytes = fs::read(dst.join("drive_c/Program Files/Common Files/VST3/Xfer/StreamSynth.vst3")).unwrap();
        assert_eq!(restored_bytes.len(), 64 * 1024);

        safe_remove_path(&dir).unwrap();
    }

    #[test]
    fn test_split_and_reassemble_multipart_files() {
        let dir = std::env::temp_dir().join(format!("instr_split_{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let src = dir.join("big.vstpack.zst");
        let original: Vec<u8> = (0..(250 * 1024)).map(|i| (i % 251) as u8).collect();
        fs::write(&src, &original).unwrap();

        let parts = github::split_file_if_needed(&src, 100 * 1024).unwrap();
        assert_eq!(parts.len(), 3);
        assert!(!src.exists());
        assert!(parts[0].file_name().unwrap().to_str().unwrap().ends_with(".part001"));
        assert!(parts[1].file_name().unwrap().to_str().unwrap().ends_with(".part002"));
        assert!(parts[2].file_name().unwrap().to_str().unwrap().ends_with(".part003"));

        let out = dir.join("reassembled.vstpack.zst");
        github::reassemble_parts(&parts, &out).unwrap();
        assert_eq!(fs::read(&out).unwrap(), original);

        safe_remove_path(&dir).unwrap();
    }

    #[test]
    fn test_restore_sets_source_repo_and_bundle_size_not_inflated() {
        let dir = std::env::temp_dir().join(format!("instr_src_bundle_{}", std::process::id()));
        let src = dir.join("src");
        let dst = dir.join("dst");
        let vst3 = src.join("drive_c/Program Files/Common Files/VST3/Acme");
        let shared = src.join("drive_c/ProgramData/Acme/SharedLib.bin");
        fs::create_dir_all(&vst3).unwrap();
        fs::create_dir_all(shared.parent().unwrap()).unwrap();
        fs::create_dir_all(dst.join("drive_c/users/bob")).unwrap();

        let bin_a = vst3.join("SynthA.vst3");
        let bin_b = vst3.join("SynthB.vst3");
        fs::write(&bin_a, vec![1u8; 1024]).unwrap();
        fs::write(&bin_b, vec![2u8; 2048]).unwrap();
        fs::write(&shared, vec![3u8; 10_000]).unwrap();

        // Shared suite receipt referencing both modules and the shared library
        let suite_receipt = Receipt {
            installer: String::from("Acme Suite Setup.exe"),
            installed_at: serde_json::json!(1),
            new_files: vec![
                bin_a.to_string_lossy().to_string(),
                bin_b.to_string_lossy().to_string(),
                shared.to_string_lossy().to_string(),
            ],
            reg_lines_count: 0,
            reg_diff: Vec::new(),
            source_repo: None,
            source_updated_at: None,
        };
        atomic_write_json(&src.join(".vst_tracker/acme_suite.json"), &suite_receipt).unwrap();

        let prods = scan_installed_plugins(&src);
        assert_eq!(prods.len(), 2);
        for p in &prods {
            assert_eq!(p.bundle_name.as_deref(), Some("Acme"));
            // Own size must NOT include the 10_000-byte shared file
            assert!(p.size_bytes < 5_000);
            // Bundle size captures the shared suite payload separately
            assert!(p.bundle_size_bytes >= 10_000);
        }

        // Export and restore with source_repo tracking
        let pack = dir.join("acme.vstpack");
        export_vstpack(&src, &prods[..1], &pack).unwrap();
        crate::pack::restore_vstpack_with_source(&pack, &dst, Some("stickyfran/my-vault")).unwrap();
        let restored_prods = scan_installed_plugins(&dst);
        assert_eq!(restored_prods.len(), 2);
        for p in &restored_prods {
            assert_eq!(p.source_repo.as_deref(), Some("stickyfran/my-vault"));
        }

        safe_remove_path(&dir).unwrap();
    }

    #[test]
    fn test_normalize_repo_spec_and_multipart_catalog() {
        assert_eq!(
            github::normalize_repo_spec("https://github.com/owner/repo.git"),
            "owner/repo"
        );
        assert_eq!(
            github::normalize_repo_spec("https://github.com/owner/repo/"),
            "owner/repo"
        );
        assert_eq!(
            github::normalize_repo_spec("git@github.com:owner/repo.git"),
            "owner/repo"
        );
        assert_eq!(
            github::normalize_repo_spec("github.com/owner/repo"),
            "owner/repo"
        );
        assert_eq!(github::normalize_repo_spec("  owner/repo  "), "owner/repo");

        let assets = vec![
            (String::from("Single.vstpack.zst"), 100),
            (String::from("Big_Lib.vstpack.zst.part002"), 200),
            (String::from("Big_Lib.vstpack.zst.part001"), 300),
            (String::from("catalog.json"), 50),
        ];
        let cat = github::build_catalog_from_asset_names(&assets);
        assert_eq!(cat.entries.len(), 2);
        let big = cat.entries.iter().find(|e| e.name == "Big Lib").unwrap();
        assert_eq!(big.size_bytes, 500);
        assert_eq!(
            big.parts,
            vec!["Big_Lib.vstpack.zst.part001", "Big_Lib.vstpack.zst.part002"]
        );
        assert_eq!(big.asset_name, "Big_Lib.vstpack.zst");
    }

    #[test]
    fn test_reg_unicode_safe_and_wine_str_conversion_and_multiline() {
        use crate::tools::{patch_reg_user_placeholder, wine_reg_line_to_windows_reg};

        // Turkish dotted I changes byte length when lowercased; must never panic.
        let uni = "İstanbul café niño \"Path\"=\"C:\\\\users\\\\User\\\\AppData\\\\Roaming\"";
        let patched = patch_reg_user_placeholder(uni, "alice");
        assert!(patched.contains("users\\\\alice\\\\AppData"));
        assert!(patched.contains("İstanbul"));

        // Wine str(2): (REG_EXPAND_SZ) -> Windows hex(2): UTF-16LE with trailing 00,00
        let exp = wine_reg_line_to_windows_reg("\"Dir\"=str(2):\"A\"");
        assert_eq!(exp, "\"Dir\"=hex(2):41,00,00,00");

        // Wine str(7): (REG_MULTI_SZ) -> Windows hex(7): UTF-16LE with double null
        let multi = wine_reg_line_to_windows_reg("\"List\"=str(7):\"A\\0B\\0\"");
        assert_eq!(multi, "\"List\"=hex(7):41,00,00,00,42,00,00,00,00,00");

        // Multiline REG_BINARY preserved as a single logical entry in snapshot diff
        let dir = std::env::temp_dir().join(format!("instr_ml_reg_{}", std::process::id()));
        fs::create_dir_all(dir.join("drive_c")).unwrap();
        fs::write(dir.join("user.reg"), "[Software\\\\Acme]\n").unwrap();
        let snap = take_prefix_snapshot(&dir);
        fs::write(
            dir.join("user.reg"),
            "[Software\\\\Acme]\n\"Blob\"=hex:01,02,03,\\\n  04,05,06\n",
        )
        .unwrap();
        let (_files, reg) = diff_prefix_snapshot(&dir, &snap);
        assert!(reg
            .iter()
            .any(|(l, _, _)| l.contains("\"Blob\"=hex:01,02,03,\\") && l.contains("04,05,06")));
        safe_remove_path(&dir).unwrap();
    }

    #[test]
    fn test_install_windows_bat_hardening() {
        let dir = std::env::temp_dir().join(format!("instr_bat_hard_{}", std::process::id()));
        let vst3 = dir.join("drive_c/Program Files/Common Files/VST3/Acme");
        fs::create_dir_all(&vst3).unwrap();
        fs::write(vst3.join("Hard.vst3"), b"bin").unwrap();
        let prods = scan_installed_plugins(&dir);
        let pack = dir.join("hard.vstpack");
        export_vstpack(&dir, &prods, &pack).unwrap();

        let mut za = zip::ZipArchive::new(fs::File::open(&pack).unwrap()).unwrap();
        let mut bat = String::new();
        std::io::Read::read_to_string(&mut za.by_name("install_windows.bat").unwrap(), &mut bat)
            .unwrap();
        assert!(bat.contains("net session"));
        assert!(bat.contains("for /D %%D in (\"drive_c\\*\")"));
        assert!(bat.contains("reg.exe import"));
        assert!(bat.contains("external_drives"));
        safe_remove_path(&dir).unwrap();
    }

    #[test]
    fn test_compare_versions_and_catalog_update_detection() {
        use std::cmp::Ordering;
        assert_eq!(github::compare_versions("1.10.0", "1.2.0"), Ordering::Greater);
        assert_eq!(github::compare_versions("v2.0.0", "2.0"), Ordering::Equal);
        assert_eq!(github::compare_versions("1.0.0", "1.0.1"), Ordering::Less);

        let dir = std::env::temp_dir().join(format!("instr_upd_det_{}", std::process::id()));
        let src = dir.join("src");
        let dst = dir.join("dst");
        let vst3 = src.join("drive_c/Program Files/Common Files/VST3/Acme");
        fs::create_dir_all(&vst3).unwrap();
        fs::create_dir_all(dst.join("drive_c/users/bob")).unwrap();
        fs::write(vst3.join("UpdSynth.vst3"), b"v1").unwrap();

        let src_prods = scan_installed_plugins(&src);
        let pack = dir.join("updsynth.vstpack");
        export_vstpack(&src, &src_prods, &pack).unwrap();

        let mut entry = github::GhCatalogEntry {
            name: String::from("UpdSynth"),
            vendor: String::from("Acme"),
            version: String::from("1.0.0"),
            formats: vec![String::from("VST3")],
            asset_name: String::from("updsynth.vstpack"),
            size_bytes: 100,
            updated_at: 1000,
            parts: Vec::new(),
            is_bundle: false,
            included_plugins: vec![String::from("UpdSynth")],
        };

        // Not installed -> Available
        assert_eq!(
            github::catalog_entry_status(&entry, &scan_installed_plugins(&dst)),
            github::CatalogInstallStatus::Available
        );

        // Installed with source_updated_at=1000 and higher installed_at -> UpToDate
        crate::pack::restore_vstpack_with_metadata(
            &pack,
            &dst,
            Some("stickyfran/vault"),
            Some(1000),
        )
        .unwrap();
        let installed_after = scan_installed_plugins(&dst);
        assert_eq!(installed_after[0].source_updated_at, Some(1000));
        assert_eq!(
            github::catalog_entry_status(&entry, &installed_after),
            github::CatalogInstallStatus::UpToDate
        );

        // Remote timestamp newer than installed_at -> UpdateAvailable
        let future_ts = installed_after[0].installed_at.saturating_add(500);
        entry.updated_at = future_ts;
        assert_eq!(
            github::catalog_entry_status(&entry, &installed_after),
            github::CatalogInstallStatus::UpdateAvailable
        );

        // After updating receipt with future_ts -> UpToDate again
        crate::pack::restore_vstpack_with_metadata(
            &pack,
            &dst,
            Some("stickyfran/vault"),
            Some(future_ts),
        )
        .unwrap();
        assert_eq!(
            github::catalog_entry_status(&entry, &scan_installed_plugins(&dst)),
            github::CatalogInstallStatus::UpToDate
        );

        safe_remove_path(&dir).unwrap();
    }

    #[test]
    fn test_github_multipart_limit_and_cleanup_reassemble() {
        // GitHub Releases enforces a strict 2 GiB per-asset ceiling.
        assert!(github::MAX_PART_BYTES < 2 * 1024 * 1024 * 1024);

        let dir = std::env::temp_dir().join(format!("instr_mp_clean_{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let src = dir.join("huge.vstpack.zst");
        let original: Vec<u8> = (0..(310 * 1024)).map(|i| (i % 241) as u8).collect();
        fs::write(&src, &original).unwrap();

        let max_part = 100 * 1024;
        let parts = github::split_file_if_needed(&src, max_part).unwrap();
        assert_eq!(parts.len(), 4);
        assert!(!src.exists());
        for p in &parts {
            assert!(p.exists());
        }

        let out = dir.join("rebuilt.vstpack.zst");
        github::reassemble_parts_and_cleanup(&parts, &out, true).unwrap();
        assert_eq!(fs::read(&out).unwrap(), original);
        for p in &parts {
            assert!(!p.exists(), "Part {:?} should be deleted during reassembly", p);
        }

        safe_remove_path(&dir).unwrap();
    }

    #[test]
    #[ignore]
    fn test_diagnose_real_prefix() {
        let prefix = detect_wine_prefix();
        let all_receipts = load_all_receipts(&prefix);
        let products = scan_installed_plugins(&prefix);
        let tracked = products.iter().filter(|p| p.tracked).count();
        let untracked = products.len() - tracked;
        println!("PREFIX: {}", prefix.display());
        println!("RECEIPTS LOADED: {}", all_receipts.len());
        println!("PRODUCTS: {} (tracked: {}, untracked: {})", products.len(), tracked, untracked);
        for p in &products {
            println!("  [{}] {} | vendor={} | fmts={:?} | rec={}",
                if p.tracked { "OK" } else { "NO" },
                p.name, p.vendor, p.formats, p.receipt_count);
        }
    }
}
