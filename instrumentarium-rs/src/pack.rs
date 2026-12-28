use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
#[cfg(all(not(test), not(target_os = "windows")))]
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};
use walkdir::WalkDir;
use zip::write::SimpleFileOptions;
use zip::{ZipArchive, ZipWriter};

use crate::models::{ExportFormat, PluginProduct, Receipt, VstPackManifest, VstPackProductEntry};
use crate::scanner::{build_receipt_index, load_all_receipts, receipts_for_product_indexed};
#[cfg(all(not(test), target_os = "windows"))]
use crate::tools::cmd_no_window;
#[cfg(all(not(test), not(target_os = "windows")))]
use crate::tools::sync_wineserver;
use crate::tools::{
    atomic_write_json, decode_reg_bytes, encode_utf16le_bom, extract_wine_registry_keys,
    get_drive_c_path, get_primary_wine_user, map_user_relpath, patch_reg_user_placeholder,
    to_agnostic_relpath, tracker_dir,
};

fn map_external_drive_relpath(wine_prefix: &Path, fpath: &Path) -> Option<String> {
    #[cfg(target_os = "windows")]
    {
        let _ = wine_prefix;
        let s = fpath.to_string_lossy();
        let bytes = s.as_bytes();
        if bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
            let drive = (bytes[0] as char).to_ascii_uppercase();
            if drive != 'C' && (bytes[2] == b'\\' || bytes[2] == b'/') {
                let rel = s[3..].replace('\\', "/");
                return Some(format!("external_drives/{}/{}", drive, rel));
            }
        }
        None
    }
    #[cfg(not(target_os = "windows"))]
    {
        let dosdevices = wine_prefix.join("dosdevices");
        let entries = fs::read_dir(&dosdevices).ok()?;
        for entry in entries.flatten() {
            let fname = entry.file_name().to_string_lossy().to_string();
            let fb = fname.as_bytes();
            if fb.len() == 2 && fb[0].is_ascii_alphabetic() && fb[1] == b':' {
                let drive = (fb[0] as char).to_ascii_uppercase();
                if drive == 'C' || drive == 'Z' {
                    continue;
                }
                if let Ok(target) = fs::canonicalize(entry.path()) {
                    if let Ok(rel) = fpath.strip_prefix(&target) {
                        let rel_norm = rel.to_string_lossy().replace('\\', "/");
                        return Some(format!("external_drives/{}/{}", drive, rel_norm));
                    }
                }
            }
        }
        None
    }
}

pub fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn export_vstpack(
    wine_prefix: &Path,
    products: &[PluginProduct],
    out_path: &Path,
) -> Result<(), String> {
    let is_zst = out_path
        .to_string_lossy()
        .to_lowercase()
        .ends_with(".zst");
    let fmt = if is_zst {
        ExportFormat::Zstd3
    } else {
        ExportFormat::Zip
    };
    export_vstpack_with_options(wine_prefix, products, out_path, fmt)
}

pub fn export_vstpack_with_options(
    wine_prefix: &Path,
    products: &[PluginProduct],
    out_path: &Path,
    format: ExportFormat,
) -> Result<(), String> {
    let zstd_level = match format {
        ExportFormat::Zstd3 => Some(3),
        ExportFormat::Zstd10 => Some(10),
        ExportFormat::Zstd19 => Some(19),
        ExportFormat::Zip | ExportFormat::Store => None,
    };
    let zip_target = if zstd_level.is_some() {
        out_path.with_extension("tmp.zip")
    } else {
        out_path.to_path_buf()
    };

    let drive_c = get_drive_c_path(wine_prefix);
    let mut manifest = VstPackManifest {
        format: String::from("vstpack-1.0"),
        created_at: unix_now(),
        source_os: if cfg!(target_os = "windows") {
            String::from("Windows (Native)")
        } else {
            String::from("Linux (Wine)")
        },
        compatibility: vec![
            String::from("Linux (Instrumentarium)"),
            String::from("Windows 10/11 (Native)"),
        ],
        products: Vec::new(),
    };

    let mut build_zip = || -> Result<(), String> {
        let file = File::create(&zip_target).map_err(|e| e.to_string())?;
        let mut zip = ZipWriter::new(file);
        // Avoid double compression when wrapping in Zstd, and always enable ZIP64 for >4 GiB files.
        let comp_method = if zstd_level.is_some() || matches!(format, ExportFormat::Store) {
            zip::CompressionMethod::Stored
        } else {
            zip::CompressionMethod::Deflated
        };
        let options = SimpleFileOptions::default()
            .compression_method(comp_method)
            .large_file(true);

        let all_receipts = load_all_receipts(wine_prefix);
        let receipt_index = build_receipt_index(&all_receipts);
        let mut written_zip_entries: HashSet<String> = HashSet::new();
        let mut reg_targets: Vec<String> = Vec::new();
        let mut receipt_reg_lines: Vec<String> = Vec::new();

        for prod in products {
            let mut all_paths: Vec<PathBuf> = prod.files.clone();
            let prod_receipts = receipts_for_product_indexed(prod, &all_receipts, &receipt_index);
            for r in &prod_receipts {
                for nf in &r.data.new_files {
                    let np = PathBuf::from(nf);
                    if np.exists() && !all_paths.contains(&np) {
                        all_paths.push(np);
                    }
                }
                for line in &r.data.reg_diff {
                    let t = line.trim();
                    receipt_reg_lines.push(t.to_string());
                    if t.starts_with('[') && t.ends_with(']') {
                        let inner = t[1..t.len() - 1].replace('/', "\\");
                        let parts: Vec<&str> = inner.split('\\').collect();
                        // Handle `[Software\Vendor\...]` and `[HKEY_...\Software\Vendor\...]`
                        let sw_idx = parts.iter().position(|p| p.eq_ignore_ascii_case("software"));
                        if let Some(i) = sw_idx {
                            if let Some(vendor) = parts.get(i + 1) {
                                let vl = vendor.to_lowercase();
                                if !matches!(
                                    vl.as_str(),
                                    "classes" | "microsoft" | "wine" | "wow6432node"
                                ) {
                                    reg_targets.push(format!("software\\{}", vendor));
                                }
                            }
                        }
                    }
                }
            }
            receipt_reg_lines.extend(prod.reg_lines.iter().cloned());

            let mut rel_files = Vec::new();
            let mut add_file = |fpath: &Path| -> Result<(), String> {
                let rel_str = if let Ok(rel) = fpath.strip_prefix(&drive_c) {
                    let agnostic = to_agnostic_relpath(&rel.to_string_lossy());
                    format!("drive_c/{}", agnostic)
                } else if let Some(ext_rel) = map_external_drive_relpath(wine_prefix, fpath) {
                    ext_rel
                } else {
                    eprintln!(
                        "Aviso: archivo fuera de drive_c/unidades omitido: {}",
                        fpath.display()
                    );
                    return Ok(());
                };
                if !rel_files.contains(&rel_str) {
                    rel_files.push(rel_str.clone());
                }
                if written_zip_entries.insert(rel_str.clone()) {
                    zip.start_file(&rel_str, options).map_err(|e| e.to_string())?;
                    let mut reader = BufReader::new(File::open(fpath).map_err(|e| e.to_string())?);
                    std::io::copy(&mut reader, &mut zip).map_err(|e| e.to_string())?;
                }
                Ok(())
            };

            for fpath in &all_paths {
                if fpath.is_file() {
                    add_file(fpath)?;
                } else if fpath.is_dir() {
                    for entry in WalkDir::new(fpath).into_iter().filter_map(|e| e.ok()) {
                        let ep = entry.path();
                        if ep.is_file() {
                            add_file(ep)?;
                        }
                    }
                }
            }

            if !prod.name.is_empty() {
                reg_targets.push(format!("software\\{}", prod.name));
                let compact: String = prod
                    .name
                    .chars()
                    .filter(|c| c.is_ascii_alphanumeric())
                    .collect();
                if !compact.is_empty() {
                    reg_targets.push(format!("software\\{}", compact));
                }
            }
            if !prod.vendor.is_empty() && prod.vendor != "Desconocido" {
                reg_targets.push(format!("software\\{}", prod.vendor));
            }
            manifest.products.push(VstPackProductEntry {
                name: prod.name.clone(),
                vendor: prod.vendor.clone(),
                version: prod.version.clone(),
                formats: prod.formats.iter().cloned().collect(),
                files: rel_files,
            });
        }

        let reg_dump = extract_wine_registry_keys(wine_prefix, &reg_targets, &receipt_reg_lines);
        let has_reg = reg_dump.lines().any(|l| {
            let t = l.trim();
            !t.is_empty() && !t.starts_with("Windows Registry Editor")
        });

        if has_reg {
            zip.start_file("registry.reg", options)
                .map_err(|e| e.to_string())?;
            let utf16_bytes = encode_utf16le_bom(&reg_dump);
            zip.write_all(&utf16_bytes)
                .map_err(|e| e.to_string())?;
        }

        let install_win = concat!(
            "@echo off\r\n",
            "setlocal EnableDelayedExpansion\r\n",
            "cd /d \"%~dp0\"\r\n",
            "title Instrumentarium VSTPack - Windows Installer\r\n",
            "net session >nul 2>&1\r\n",
            "if %ERRORLEVEL% NEQ 0 (\r\n",
            "    echo [ERROR] Ejecuta este script como Administrador.\r\n",
            "    pause\r\n",
            "    exit /b 1\r\n",
            ")\r\n",
            "set \"COPY_ERR=0\"\r\n",
            "if exist \"drive_c\" (\r\n",
            "    for /D %%D in (\"drive_c\\*\") do (\r\n",
            "        if /I not \"%%~nxD\"==\"users\" (\r\n",
            "            if not exist \"%SystemDrive%\\%%~nxD\" mkdir \"%SystemDrive%\\%%~nxD\"\r\n",
            "            xcopy /E /I /Y /Q \"%%D\\*\" \"%SystemDrive%\\%%~nxD\\\"\r\n",
            "            if !ERRORLEVEL! NEQ 0 set \"COPY_ERR=1\"\r\n",
            "        )\r\n",
            "    )\r\n",
            ")\r\n",
            "if exist \"drive_c\\users\\Public\" (\r\n",
            "    if not exist \"%PUBLIC%\" mkdir \"%PUBLIC%\"\r\n",
            "    xcopy /E /I /Y /Q \"drive_c\\users\\Public\\*\" \"%PUBLIC%\\\"\r\n",
            "    if !ERRORLEVEL! NEQ 0 set \"COPY_ERR=1\"\r\n",
            ")\r\n",
            "for /D %%U in (\"drive_c\\users\\*\") do (\r\n",
            "    if /I not \"%%~nxU\"==\"Public\" if /I not \"%%~nxU\"==\"Default\" if /I not \"%%~nxU\"==\"Default User\" if /I not \"%%~nxU\"==\"All Users\" (\r\n",
            "        if exist \"%%U\\AppData\\Roaming\" ( xcopy /E /I /Y /Q \"%%U\\AppData\\Roaming\\*\" \"%APPDATA%\\\" & if !ERRORLEVEL! NEQ 0 set \"COPY_ERR=1\" )\r\n",
            "        if exist \"%%U\\AppData\\Local\" ( xcopy /E /I /Y /Q \"%%U\\AppData\\Local\\*\" \"%LOCALAPPDATA%\\\" & if !ERRORLEVEL! NEQ 0 set \"COPY_ERR=1\" )\r\n",
            "        if exist \"%%U\\AppData\\LocalLow\" ( xcopy /E /I /Y /Q \"%%U\\AppData\\LocalLow\\*\" \"%USERPROFILE%\\AppData\\LocalLow\\\" & if !ERRORLEVEL! NEQ 0 set \"COPY_ERR=1\" )\r\n",
            "        if exist \"%%U\\Documents\" ( xcopy /E /I /Y /Q \"%%U\\Documents\\*\" \"%USERPROFILE%\\Documents\\\" & if !ERRORLEVEL! NEQ 0 set \"COPY_ERR=1\" )\r\n",
            "        if exist \"%%U\\Music\" ( xcopy /E /I /Y /Q \"%%U\\Music\\*\" \"%USERPROFILE%\\Music\\\" & if !ERRORLEVEL! NEQ 0 set \"COPY_ERR=1\" )\r\n",
            "    )\r\n",
            ")\r\n",
            "if exist \"external_drives\" (\r\n",
            "    for /D %%X in (\"external_drives\\*\") do (\r\n",
            "        if exist \"%%~nxX:\\\" (\r\n",
            "            xcopy /E /I /Y /Q \"%%X\\*\" \"%%~nxX:\\\"\r\n",
            "            if !ERRORLEVEL! NEQ 0 set \"COPY_ERR=1\"\r\n",
            "        ) else (\r\n",
            "            echo [AVISO] Unidad %%~nxX:\\ no encontrada; se omite external_drives\\%%~nxX.\r\n",
            "        )\r\n",
            "    )\r\n",
            ")\r\n",
            "set \"REG_ERR=0\"\r\n",
            "if exist \"registry.reg\" (\r\n",
            "    powershell -NoProfile -Command \"$c=[IO.File]::ReadAllText('registry.reg'); $p=[regex]::Replace($c,'([Cc]:[\\\\/]+[Uu][Ss][Ee][Rr][Ss][\\\\/]+)User([\\\\/]+|$)',{param($m) $m.Groups[1].Value + $env:USERNAME + $m.Groups[2].Value}); [IO.File]::WriteAllText('temp_import.reg',$p,[Text.Encoding]::Unicode)\"\r\n",
            "    set \"REG_FILE=registry.reg\"\r\n",
            "    if exist \"temp_import.reg\" set \"REG_FILE=temp_import.reg\"\r\n",
            "    reg.exe import \"!REG_FILE!\"\r\n",
            "    if !ERRORLEVEL! NEQ 0 (\r\n",
            "        echo [AVISO] reg import fallo, reintentando con regedit...\r\n",
            "        regedit.exe /s \"!REG_FILE!\"\r\n",
            "        if !ERRORLEVEL! NEQ 0 set \"REG_ERR=1\"\r\n",
            "    )\r\n",
            "    if exist \"temp_import.reg\" del \"temp_import.reg\" >nul 2>&1\r\n",
            ")\r\n",
            "if \"!COPY_ERR!\"==\"1\" echo [AVISO] Hubo errores al copiar algunos archivos.\r\n",
            "if \"!REG_ERR!\"==\"1\" echo [AVISO] Hubo errores al importar claves de registro.\r\n",
            "if \"!COPY_ERR!\"==\"0\" if \"!REG_ERR!\"==\"0\" echo Instalacion completada correctamente.\r\n",
            "pause\r\n",
        );
        zip.start_file("install_windows.bat", options)
            .map_err(|e| e.to_string())?;
        zip.write_all(install_win.as_bytes())
            .map_err(|e| e.to_string())?;

        let install_lin = concat!(
            "#!/usr/bin/env bash\n",
            "set -euo pipefail\n",
            "PREFIX=\"${ABLETON_WINEPREFIX:-${WINEPREFIX:-$HOME/.wine-ableton}}\"\n",
            "here=\"$(cd \"$(dirname \"$0\")\" && pwd)\"\n",
            "mkdir -p \"$PREFIX/drive_c\"\n",
            "if [ -d \"$here/drive_c\" ]; then\n",
            "  for item in \"$here/drive_c\"/*; do\n",
            "    b=\"$(basename \"$item\")\"\n",
            "    [ \"$b\" != \"users\" ] && cp -ru \"$item\" \"$PREFIX/drive_c/\"\n",
            "  done\n",
            "  TARGET_USER=\"$(ls \"$PREFIX/drive_c/users\" 2>/dev/null | grep -viE '^(public|default|all users|default user)$' | head -n 1 || echo \"${USER:-user}\")\"\n",
            "  if [ -d \"$here/drive_c/users\" ]; then\n",
            "    for udir in \"$here/drive_c/users\"/*; do\n",
            "      [ -d \"$udir\" ] || continue\n",
            "      ub=\"$(basename \"$udir\")\"\n",
            "      case \"$ub\" in Public|Default|\"default user\"|\"All Users\") dest=\"$PREFIX/drive_c/users/$ub\";; *) dest=\"$PREFIX/drive_c/users/$TARGET_USER\";; esac\n",
            "      mkdir -p \"$dest\" && cp -ru \"$udir/.\" \"$dest/\"\n",
            "    done\n",
            "  fi\n",
            "fi\n",
            "if [ -f \"$here/registry.reg\" ]; then\n",
            "  TARGET_USER=\"${TARGET_USER:-$(ls \"$PREFIX/drive_c/users\" 2>/dev/null | grep -viE '^(public|default|all users|default user)$' | head -n 1 || echo \"${USER:-user}\")}\"\n",
            "  TEMP_REG=\"/tmp/vstpack_restore_$$.reg\"\n",
            "  if command -v python3 >/dev/null 2>&1; then\n",
            "    python3 -c \"import re,sys; b=open(sys.argv[1],'rb').read(); t=b.decode('utf-16le',errors='ignore') if b[:2]==b'\\xff\\xfe' else b.decode('utf-8',errors='ignore'); p=re.sub(r'([Cc]:(?:\\\\\\\\|\\\\|/)+[Uu][Ss][Ee][Rr][Ss](?:\\\\\\\\|\\\\|/)+)User((?:\\\\\\\\|\\\\|/)+|$)', lambda m: m.group(1)+sys.argv[2]+m.group(2), t); open(sys.argv[3],'wb').write(b'\\xff\\xfe'+p.encode('utf-16le'))\" \"$here/registry.reg\" \"$TARGET_USER\" \"$TEMP_REG\"\n",
            "  else\n",
            "    cp \"$here/registry.reg\" \"$TEMP_REG\"\n",
            "  fi\n",
            "  WINEPREFIX=\"$PREFIX\" WINEDEBUG=-all wine regedit /s \"$TEMP_REG\"\n",
            "  rm -f \"$TEMP_REG\"\n",
            "fi\n",
        );
        zip.start_file("install_linux.sh", options)
            .map_err(|e| e.to_string())?;
        zip.write_all(install_lin.as_bytes())
            .map_err(|e| e.to_string())?;

        let readme = "# Instrumentarium VSTPack\n\n\
## Linux (Wine)\n\
Arrastra este `.vstpack` en Instrumentarium o ejecuta `./install_linux.sh`.\n\n\
## Windows\n\
Descomprime el archivo y ejecuta `install_windows.bat` como Administrador.\n";
        zip.start_file("README.md", options)
            .map_err(|e| e.to_string())?;
        zip.write_all(readme.as_bytes())
            .map_err(|e| e.to_string())?;

        let manifest_json = serde_json::to_string_pretty(&manifest).map_err(|e| e.to_string())?;
        zip.start_file("manifest.json", options)
            .map_err(|e| e.to_string())?;
        zip.write_all(manifest_json.as_bytes())
            .map_err(|e| e.to_string())?;
        zip.finish().map_err(|e| e.to_string())?;
        Ok(())
    };

    if let Err(e) = build_zip() {
        if zstd_level.is_some() {
            let _ = fs::remove_file(&zip_target);
        }
        return Err(e);
    }

    if let Some(lvl) = zstd_level {
        let enc_res = (|| -> Result<(), String> {
            let src_file = BufReader::new(File::open(&zip_target).map_err(|e| e.to_string())?);
            let dst_file = BufWriter::new(File::create(out_path).map_err(|e| e.to_string())?);
            zstd::stream::copy_encode(src_file, dst_file, lvl).map_err(|e| e.to_string())?;
            Ok(())
        })();
        let _ = fs::remove_file(&zip_target);
        enc_res?;
    }
    Ok(())
}

pub struct InspectedPack {
    pub manifest: VstPackManifest,
    pub manifest_json: String,
    pub files: Vec<(String, u64, u64)>, // name, size, compressed_size
    pub reg_lines: Vec<String>,
}

fn open_pack_zip(pack_path: &Path) -> Result<(File, Option<PathBuf>), String> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static TMP_SEQ: AtomicU64 = AtomicU64::new(0);
    let is_zst = pack_path
        .to_string_lossy()
        .to_lowercase()
        .ends_with(".zst");
    if !is_zst {
        let f = File::open(pack_path).map_err(|e| e.to_string())?;
        return Ok((f, None));
    }
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = crate::tools::effective_temp_dir().join(format!(
        "instr_pack_{}_{}_{}.zip",
        std::process::id(),
        unix_now(),
        seq
    ));
    {
        let src = BufReader::new(File::open(pack_path).map_err(|e| e.to_string())?);
        let mut dst = BufWriter::new(File::create(&tmp).map_err(|e| e.to_string())?);
        zstd::stream::copy_decode(src, &mut dst).map_err(|e| e.to_string())?;
        dst.flush().map_err(|e| e.to_string())?;
    }
    let f = File::open(&tmp).map_err(|e| e.to_string())?;
    Ok((f, Some(tmp)))
}

pub fn inspect_vstpack_full(pack_path: &Path) -> Result<InspectedPack, String> {
    let (file, tmp_cleanup) = open_pack_zip(pack_path)?;
    let mut archive = ZipArchive::new(file).map_err(|e| e.to_string())?;

    let mut manifest_json = String::new();
    if let Ok(mut mf) = archive.by_name("manifest.json") {
        mf.read_to_string(&mut manifest_json)
            .map_err(|e| e.to_string())?;
    }
    let manifest: VstPackManifest = if manifest_json.is_empty() {
        VstPackManifest {
            format: String::from("vstpack-1.0"),
            created_at: 0,
            source_os: String::from("Desconocido"),
            compatibility: Vec::new(),
            products: Vec::new(),
        }
    } else {
        serde_json::from_str(&manifest_json).map_err(|e| e.to_string())?
    };

    let mut reg_lines = Vec::new();
    if let Ok(mut rf) = archive.by_name("registry.reg") {
        let mut rbuf = Vec::new();
        if rf.read_to_end(&mut rbuf).is_ok() {
            reg_lines = decode_reg_bytes(&rbuf)
                .lines()
                .map(|l| l.to_string())
                .collect();
        }
    }

    let mut files = Vec::new();
    for i in 0..archive.len() {
        if let Ok(entry) = archive.by_index(i) {
            if !entry.is_dir() {
                files.push((entry.name().to_string(), entry.size(), entry.compressed_size()));
            }
        }
    }

    if let Some(t) = tmp_cleanup {
        let _ = fs::remove_file(t);
    }

    Ok(InspectedPack {
        manifest,
        manifest_json,
        files,
        reg_lines,
    })
}

pub fn restore_vstpack(pack_path: &Path, wine_prefix: &Path) -> Result<usize, String> {
    restore_vstpack_with_source(pack_path, wine_prefix, None)
}

pub fn restore_vstpack_with_source(
    pack_path: &Path,
    wine_prefix: &Path,
    source_repo: Option<&str>,
) -> Result<usize, String> {
    restore_vstpack_with_metadata(pack_path, wine_prefix, source_repo, None)
}

pub fn restore_vstpack_with_metadata(
    pack_path: &Path,
    wine_prefix: &Path,
    source_repo: Option<&str>,
    source_updated_at: Option<u64>,
) -> Result<usize, String> {
    let (file, tmp_cleanup) = open_pack_zip(pack_path)?;
    let result = restore_vstpack_inner(
        file,
        pack_path,
        wine_prefix,
        source_repo,
        source_updated_at,
    );
    if let Some(t) = tmp_cleanup {
        let _ = fs::remove_file(t);
    }
    result
}

fn resolve_restore_destination(
    enclosed: &Path,
    base_real: &Path,
    drive_c_root: &Path,
    target_user: &str,
) -> (PathBuf, PathBuf) {
    use std::path::Component;
    let comps: Vec<Component<'_>> = enclosed.components().collect();
    if let Some(first) = comps.first() {
        let first_s = first.as_os_str().to_string_lossy();
        if first_s.eq_ignore_ascii_case("drive_c") {
            let mut rest = PathBuf::new();
            for c in &comps[1..] {
                rest.push(c.as_os_str());
            }
            let mapped = map_user_relpath(&rest, target_user);
            let guard = fs::canonicalize(drive_c_root).unwrap_or_else(|_| drive_c_root.to_path_buf());
            return (drive_c_root.join(mapped), guard);
        }
        if first_s.eq_ignore_ascii_case("external_drives") && comps.len() >= 3 {
            let drive_letter = comps[1].as_os_str().to_string_lossy().to_uppercase();
            let mut rest = PathBuf::new();
            for c in &comps[2..] {
                rest.push(c.as_os_str());
            }
            #[cfg(target_os = "windows")]
            {
                let drive_root = PathBuf::from(format!("{}:\\", drive_letter));
                let guard = fs::canonicalize(&drive_root).unwrap_or_else(|_| drive_root.clone());
                return (drive_root.join(rest), guard);
            }
            #[cfg(not(target_os = "windows"))]
            {
                let dos_link = base_real
                    .join("dosdevices")
                    .join(format!("{}:", drive_letter.to_lowercase()));
                if dos_link.exists() {
                    let guard = fs::canonicalize(&dos_link).unwrap_or_else(|_| dos_link.clone());
                    return (dos_link.join(rest), guard);
                }
                let fallback_root = drive_c_root.join("ExternalDrives").join(&drive_letter);
                let guard = fs::canonicalize(drive_c_root).unwrap_or_else(|_| drive_c_root.to_path_buf());
                return (fallback_root.join(rest), guard);
            }
        }
    }
    let mapped_rel = map_user_relpath(enclosed, target_user);
    (base_real.join(mapped_rel), base_real.to_path_buf())
}

fn restore_vstpack_inner(
    file: File,
    pack_path: &Path,
    wine_prefix: &Path,
    source_repo: Option<&str>,
    source_updated_at: Option<u64>,
) -> Result<usize, String> {
    let mut archive = ZipArchive::new(file).map_err(|e| e.to_string())?;
    let base_real = if cfg!(target_os = "windows") {
        get_drive_c_path(wine_prefix)
    } else {
        fs::create_dir_all(wine_prefix).map_err(|e| e.to_string())?;
        fs::canonicalize(wine_prefix).unwrap_or_else(|_| wine_prefix.to_path_buf())
    };
    let drive_c_root = get_drive_c_path(&base_real);
    fs::create_dir_all(&drive_c_root).map_err(|e| e.to_string())?;
    let target_user = get_primary_wine_user(&drive_c_root);
    let mut count = 0;
    let mut restored_files = Vec::new();
    let mut restored_reg_lines: Vec<String> = Vec::new();
    let mut reg_to_merge: Option<PathBuf> = None;
    let mut manifest_products: Vec<VstPackProductEntry> = Vec::new();
    if let Ok(mut mf) = archive.by_name("manifest.json") {
        let mut buf = String::new();
        if mf.read_to_string(&mut buf).is_ok() {
            if let Ok(m) = serde_json::from_str::<VstPackManifest>(&buf) {
                manifest_products = m.products;
            }
        }
    }

    for i in 0..archive.len() {
        let mut entry = archive.by_index(i).map_err(|e| e.to_string())?;
        let Some(enclosed) = entry.enclosed_name() else {
            continue;
        };
        if enclosed == Path::new("manifest.json")
            || enclosed == Path::new("install_windows.bat")
            || enclosed == Path::new("install_linux.sh")
            || enclosed == Path::new("README.md")
        {
            continue;
        }
        if enclosed == Path::new("registry.reg") {
            let mut raw = Vec::new();
            entry.read_to_end(&mut raw).map_err(|e| e.to_string())?;
            let decoded = decode_reg_bytes(&raw);
            let patched = patch_reg_user_placeholder(&decoded, &target_user);
            restored_reg_lines = patched
                .lines()
                .map(|l| l.trim_end_matches('\r').to_string())
                .filter(|l| {
                    let t = l.trim();
                    !t.is_empty() && !t.starts_with("Windows Registry Editor")
                })
                .collect();
            let tmp_reg = crate::tools::effective_temp_dir().join(format!(
                "instr_reg_{}_{}.reg",
                std::process::id(),
                unix_now()
            ));
            fs::write(&tmp_reg, encode_utf16le_bom(&patched)).map_err(|e| e.to_string())?;
            reg_to_merge = Some(tmp_reg);
            continue;
        }
        let (dest, guard_root) =
            resolve_restore_destination(&enclosed, &base_real, &drive_c_root, &target_user);
        if entry.is_dir() {
            fs::create_dir_all(&dest).map_err(|e| e.to_string())?;
        } else {
            if let Some(parent) = dest.parent() {
                fs::create_dir_all(parent).map_err(|e| e.to_string())?;
                // Symlink guard: parent must still resolve inside the allowed root.
                let real_parent = fs::canonicalize(parent).map_err(|e| e.to_string())?;
                if !real_parent.starts_with(&guard_root) {
                    continue;
                }
            }
            if fs::symlink_metadata(&dest).map(|m| m.file_type().is_symlink()).unwrap_or(false) {
                let _ = fs::remove_file(&dest);
            }
            let mut out = File::create(&dest).map_err(|e| e.to_string())?;
            std::io::copy(&mut entry, &mut out).map_err(|e| e.to_string())?;
            restored_files.push(dest.to_string_lossy().to_string());
            count += 1;
        }
    }

    if let Some(reg_path) = reg_to_merge {
        #[cfg(not(test))]
        {
            #[cfg(target_os = "windows")]
            {
                let reg_str = reg_path.to_string_lossy().to_string();
                let ok = cmd_no_window("reg")
                    .args(["import", &reg_str])
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .status()
                    .map(|s| s.success())
                    .unwrap_or(false);
                if !ok {
                    let ok2 = cmd_no_window("regedit.exe")
                        .args(["/s", &reg_str])
                        .status()
                        .map(|s| s.success())
                        .unwrap_or(false);
                    if !ok2 {
                        eprintln!("Aviso: no se pudo importar registry.reg en Windows");
                    }
                }
            }
            #[cfg(not(target_os = "windows"))]
            {
                let reg_status = Command::new(crate::tools::wine_bin())
                    .env("WINEPREFIX", wine_prefix)
                    .env("WINEDEBUG", "-all")
                    .arg("regedit")
                    .arg("/s")
                    .arg(&reg_path)
                    .status();
                if !matches!(&reg_status, Ok(s) if s.success()) {
                    eprintln!("Aviso: no se pudo importar registry.reg en Wine");
                }
                sync_wineserver(wine_prefix);
            }
        }
        #[cfg(test)]
        let _ = unix_now;
        let _ = fs::remove_file(reg_path);
    }

    if !restored_files.is_empty() {
        let tracker = tracker_dir(wine_prefix);
        let ts = unix_now();
        if manifest_products.len() > 1 {
            for prod in &manifest_products {
                let stem = crate::scanner::clean_stem(&prod.name);
                let receipt_path = tracker.join(format!("{}_vstpack_restore_{}.json", stem, ts));
                let prod_files: Vec<String> = prod
                    .files
                    .iter()
                    .map(|rel| {
                        let (dest, _) = resolve_restore_destination(
                            Path::new(rel),
                            &base_real,
                            &drive_c_root,
                            &target_user,
                        );
                        dest.to_string_lossy().to_string()
                    })
                    .collect();
                let receipt = Receipt {
                    installer: format!("VSTPack Restore ({})", prod.name),
                    installed_at: serde_json::json!(ts),
                    new_files: prod_files,
                    reg_lines_count: restored_reg_lines.len(),
                    reg_diff: restored_reg_lines.clone(),
                    source_repo: source_repo.map(str::to_string),
                    source_updated_at,
                };
                let _ = atomic_write_json(&receipt_path, &receipt);
            }
        } else {
            let stem = pack_path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("vstpack_restore")
                .to_lowercase();
            let receipt_path = tracker.join(format!("{}_vstpack_restore_{}.json", stem, ts));
            let receipt = Receipt {
                installer: String::from("VSTPack Restore"),
                installed_at: serde_json::json!(ts),
                new_files: restored_files,
                reg_lines_count: restored_reg_lines.len(),
                reg_diff: restored_reg_lines,
                source_repo: source_repo.map(str::to_string),
                source_updated_at,
            };
            let _ = atomic_write_json(&receipt_path, &receipt);
        }
    }

    Ok(count)
}

pub fn merge_vstpacks(sources: &[PathBuf], out_path: &Path) -> Result<usize, String> {
    let out_file = File::create(out_path).map_err(|e| e.to_string())?;
    let mut writer = ZipWriter::new(out_file);
    let options = SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated)
        .large_file(true);

    let mut merged_manifest = VstPackManifest {
        format: String::from("vstpack-1.0"),
        created_at: unix_now(),
        source_os: String::from("Linux (Wine)"),
        compatibility: vec![
            String::from("Linux (Instrumentarium)"),
            String::from("Windows 10/11 (Native)"),
        ],
        products: Vec::new(),
    };
    let mut seen_entries: HashSet<String> = HashSet::new();
    let mut merged_reg = String::from("Windows Registry Editor Version 5.00\r\n");
    let mut has_reg = false;

    for src in sources {
        let (f, tmp_cleanup) = open_pack_zip(src)?;
        let mut archive = ZipArchive::new(f).map_err(|e| e.to_string())?;

        if let Ok(mut mf) = archive.by_name("manifest.json") {
            let mut buf = String::new();
            if mf.read_to_string(&mut buf).is_ok() {
                if let Ok(m) = serde_json::from_str::<VstPackManifest>(&buf) {
                    merged_manifest.products.extend(m.products);
                }
            }
        }

        for i in 0..archive.len() {
            let mut entry = archive.by_index(i).map_err(|e| e.to_string())?;
            let name = entry.name().to_string();
            if name == "manifest.json" || entry.is_dir() {
                continue;
            }
            if name == "registry.reg" {
                let mut raw = Vec::new();
                entry.read_to_end(&mut raw).map_err(|e| e.to_string())?;
                let decoded = decode_reg_bytes(&raw);
                for line in decoded.lines() {
                    let t = line.trim();
                    if t.starts_with("Windows Registry Editor") {
                        continue;
                    }
                    if !t.is_empty() {
                        has_reg = true;
                    }
                    merged_reg.push_str(line.trim_end_matches('\r'));
                    merged_reg.push_str("\r\n");
                }
                continue;
            }
            if !seen_entries.insert(name.clone()) {
                continue;
            }
            writer.start_file(&name, options).map_err(|e| e.to_string())?;
            std::io::copy(&mut entry, &mut writer).map_err(|e| e.to_string())?;
        }
        if let Some(t) = tmp_cleanup {
            let _ = fs::remove_file(t);
        }
    }

    if has_reg {
        writer
            .start_file("registry.reg", options)
            .map_err(|e| e.to_string())?;
        writer
            .write_all(&encode_utf16le_bom(&merged_reg))
            .map_err(|e| e.to_string())?;
    }

    let manifest_json = serde_json::to_string_pretty(&merged_manifest).map_err(|e| e.to_string())?;
    writer
        .start_file("manifest.json", options)
        .map_err(|e| e.to_string())?;
    writer
        .write_all(manifest_json.as_bytes())
        .map_err(|e| e.to_string())?;
    writer.finish().map_err(|e| e.to_string())?;
    Ok(merged_manifest.products.len())
}
