use eframe::egui;
use std::path::Path;

use crate::models::{
    CaptureTab, DetailsTab, ExportFormat, ExportOptionsModal, ManualCaptureModal, PluginProduct,
    ProductDetailsModal,
};
use crate::scanner::format_size;
use crate::tools::{atomic_write_json, open_folder_in_fm, safe_remove_path};

pub enum DetailsAction {
    None,
    Close,
    ExportProduct(usize),
    InstallPack(std::path::PathBuf),
    RefreshNeeded,
}

pub enum CaptureAction {
    None,
    Discard,
    Inject {
        product_name: String,
        files: Vec<String>,
        reg_lines: Vec<String>,
    },
}

pub fn show_live_help_modal(ctx: &egui::Context, open: &mut bool) {
    if !*open {
        return;
    }
    egui::Window::new("Detección de Plugins en Ableton Live")
        .open(open)
        .collapsible(false)
        .resizable(true)
        .default_width(520.0)
        .show(ctx, |ui| {
            ui.label("Configuración recomendada en Ableton Live (Preferencias → Plug-ins):");
            ui.add_space(8.0);
            ui.monospace("• Use VST3 Plug-in System Folders: ON");
            ui.monospace("• Use VST2 Plug-in Custom Folder: ON (C:\\Program Files\\VSTPlugins)");
            ui.add_space(8.0);
            ui.label("Para forzar un re-escaneo completo en Ableton Live, mantén presionada la tecla Alt (u Option) mientras haces clic en Rescan.");
        });
}

pub fn show_product_details_modal(
    ctx: &egui::Context,
    modal: &mut Option<ProductDetailsModal>,
    wine_prefix: &Path,
) -> DetailsAction {
    let mut action = DetailsAction::None;
    let Some(m) = modal.as_mut() else {
        return action;
    };

    let mut is_open = true;
    egui::Window::new(&m.title)
        .open(&mut is_open)
        .collapsible(false)
        .resizable(true)
        .default_size([760.0, 520.0])
        .show(ctx, |ui| {
            ui.label(&m.subtitle);
            ui.add_space(8.0);

            ui.horizontal(|ui| {
                ui.selectable_value(
                    &mut m.active_tab,
                    DetailsTab::Files,
                    if m.is_inspect_mode {
                        format!("Archivos a Instalar ({})", m.files.len())
                    } else {
                        format!("Archivos ({})", m.files.len())
                    },
                );
                ui.selectable_value(
                    &mut m.active_tab,
                    DetailsTab::Registry,
                    if m.is_inspect_mode {
                        "Registro a Fusionar".to_string()
                    } else {
                        format!("Registro ({})", m.reg_lines.len())
                    },
                );
                if m.is_inspect_mode {
                    ui.selectable_value(&mut m.active_tab, DetailsTab::Manifest, "Manifiesto JSON");
                } else {
                    ui.selectable_value(
                        &mut m.active_tab,
                        DetailsTab::History,
                        format!("Historial ADN ({})", m.receipts.len()),
                    );
                }
            });
            ui.separator();
            ui.add_space(4.0);

            match m.active_tab {
                DetailsTab::Files => {
                    ui.horizontal(|ui| {
                        ui.label("Filtrar:");
                        ui.text_edit_singleline(&mut m.search_query);
                        if !m.search_query.is_empty() && ui.button("Limpiar").clicked() {
                            m.search_query.clear();
                        }
                        if ui.button("Invertir").clicked() {
                            let q_l = m.search_query.to_lowercase();
                            for item in &mut m.files {
                                if q_l.is_empty() || item.0.to_lowercase().contains(&q_l) {
                                    item.4 = !item.4;
                                }
                            }
                        }
                        if ui.button("Desmarcar").clicked() {
                            for item in &mut m.files {
                                item.4 = false;
                            }
                        }
                        let sel_count = m.files.iter().filter(|x| x.4).count();
                        ui.label(format!("{} / {} sel.", sel_count, m.files.len()));
                    });
                    ui.add_space(6.0);
                    let q = m.search_query.to_lowercase();
                    egui::ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
                        egui::Grid::new("details_files_grid")
                            .striped(true)
                            .spacing([12.0, 6.0])
                            .show(ui, |ui| {
                                ui.strong("Sel");
                                ui.strong("Ruta en Paquete");
                                ui.strong("Categoría");
                                ui.strong("Tamaño");
                                ui.end_row();
                                for (rel, cat, size, abs, sel) in &mut m.files {
                                    if !q.is_empty() && !rel.to_lowercase().contains(&q) {
                                        continue;
                                    }
                                    ui.checkbox(sel, "");
                                    let resp = ui
                                        .add(egui::Label::new(egui::RichText::new(rel.as_str()).monospace()).sense(egui::Sense::click()));
                                    resp.context_menu(|ui| {
                                        if !m.is_inspect_mode && ui.button("Abrir carpeta contenedora").clicked() {
                                            if let Some(p) = abs.parent() {
                                                open_folder_in_fm(p);
                                            }
                                            ui.close_menu();
                                        }
                                        if ui.button("Copiar ruta").clicked() {
                                            ui.ctx().copy_text(abs.display().to_string());
                                            ui.close_menu();
                                        }
                                        if ui.button(if *sel { "Desmarcar" } else { "Marcar" }).clicked() {
                                            *sel = !*sel;
                                            ui.close_menu();
                                        }
                                    });
                                    ui.label(cat.as_str());
                                    ui.monospace(format_size(*size));
                                    ui.end_row();
                                }
                            });
                    });
                    if !m.is_inspect_mode {
                        ui.add_space(6.0);
                        ui.horizontal(|ui| {
                            if ui.button("Abrir Carpeta Contenedora").clicked() {
                                if let Some((_, _, _, abs, _)) = m.files.iter().find(|x| x.4) {
                                    if let Some(p) = abs.parent() {
                                        open_folder_in_fm(p);
                                    }
                                }
                            }
                            if ui.button("Copiar Rutas").clicked() {
                                let paths: Vec<String> = m
                                    .files
                                    .iter()
                                    .filter(|x| x.4)
                                    .map(|x| x.3.display().to_string())
                                    .collect();
                                if !paths.is_empty() {
                                    ui.ctx().copy_text(paths.join("\n"));
                                }
                            }
                            if ui.button("Quitar Seleccionados del ADN").clicked() {
                                let to_remove: Vec<String> = m
                                    .files
                                    .iter()
                                    .filter(|x| x.4)
                                    .map(|x| x.3.to_string_lossy().to_lowercase())
                                    .collect();
                                for r in &mut m.receipts {
                                    r.data
                                        .new_files
                                        .retain(|nf| !to_remove.contains(&nf.to_lowercase()));
                                    let _ = atomic_write_json(&r.path, &r.data);
                                }
                                m.files.retain(|x| !x.4);
                                action = DetailsAction::RefreshNeeded;
                            }
                        });
                    }
                }
                DetailsTab::Registry => {
                    ui.horizontal(|ui| {
                        if ui.button("Copiar Registro").clicked() {
                            ui.ctx().copy_text(m.reg_lines.join("\n"));
                        }
                    });
                    ui.add_space(6.0);
                    egui::ScrollArea::vertical().max_height(330.0).show(ui, |ui| {
                        if m.reg_lines.is_empty() {
                            ui.label("Sin entradas de registro asociadas.");
                        } else {
                            for line in &m.reg_lines {
                                ui.monospace(line);
                            }
                        }
                    });
                }
                DetailsTab::History => {
                    ui.horizontal(|ui| {
                        ui.label("Filtrar:");
                        ui.text_edit_singleline(&mut m.hist_search);
                        if !m.hist_search.is_empty() && ui.button("Limpiar").clicked() {
                            m.hist_search.clear();
                        }
                        if ui.button("Desplegar Todo").clicked() {
                            for i in 0..m.receipts.len() {
                                m.expanded_receipts.insert(i);
                            }
                        }
                        if ui.button("Colapsar Todo").clicked() {
                            m.expanded_receipts.clear();
                        }
                    });
                    ui.add_space(6.0);
                    let hq = m.hist_search.to_lowercase();
                    egui::ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
                        if m.receipts.is_empty() {
                            ui.label("Sin recibos de ADN registrados.");
                        } else {
                            let mut deleted_idx = None;
                            for (idx, r) in m.receipts.iter_mut().enumerate() {
                                let rec_matches = hq.is_empty()
                                    || r.filename.to_lowercase().contains(&hq)
                                    || r.data.new_files.iter().any(|f| f.to_lowercase().contains(&hq))
                                    || r.data.reg_diff.iter().any(|l| l.to_lowercase().contains(&hq));
                                if !rec_matches {
                                    continue;
                                }
                                let expanded = !hq.is_empty() || m.expanded_receipts.contains(&idx);
                                ui.horizontal(|ui| {
                                    let arrow = if expanded { "▾" } else { "▸" };
                                    if ui.button(format!("{} {}", arrow, r.filename)).clicked() {
                                        if expanded {
                                            m.expanded_receipts.remove(&idx);
                                        } else {
                                            m.expanded_receipts.insert(idx);
                                        }
                                    }
                                    ui.label(format!(
                                        "({} archivos, {} reg)",
                                        r.data.new_files.len(),
                                        r.data.reg_diff.len()
                                    ));
                                    if ui.button("Eliminar recibo").clicked() {
                                        let _ = safe_remove_path(&r.path);
                                        deleted_idx = Some(idx);
                                    }
                                });
                                if expanded {
                                    ui.indent(format!("rec_{}", idx), |ui| {
                                        let mut del_file = None;
                                        let mut shown = 0usize;
                                        let mut total_matching = 0usize;
                                        let limit = if hq.is_empty() { 40 } else { 200 };
                                        for (fi, nf) in r.data.new_files.iter().enumerate() {
                                            if !hq.is_empty() && !nf.to_lowercase().contains(&hq) {
                                                continue;
                                            }
                                            total_matching += 1;
                                            if shown >= limit {
                                                continue;
                                            }
                                            shown += 1;
                                            ui.horizontal(|ui| {
                                                let resp = ui.add(
                                                    egui::Label::new(
                                                        egui::RichText::new(format!("  [F] {}", nf)).monospace(),
                                                    )
                                                    .sense(egui::Sense::click()),
                                                );
                                                if resp.double_clicked() {
                                                    let p = Path::new(nf);
                                                    let target = if p.is_dir() {
                                                        p
                                                    } else {
                                                        p.parent().unwrap_or(p)
                                                    };
                                                    open_folder_in_fm(target);
                                                }
                                                resp.context_menu(|ui| {
                                                    if ui.button("Abrir carpeta").clicked() {
                                                        let p = Path::new(nf);
                                                        let target = if p.is_dir() {
                                                            p
                                                        } else {
                                                            p.parent().unwrap_or(p)
                                                        };
                                                        open_folder_in_fm(target);
                                                        ui.close_menu();
                                                    }
                                                    if ui.button("Copiar ruta").clicked() {
                                                        ui.ctx().copy_text(nf.clone());
                                                        ui.close_menu();
                                                    }
                                                    if ui.button("Quitar del recibo").clicked() {
                                                        del_file = Some(fi);
                                                        ui.close_menu();
                                                    }
                                                });
                                                if ui.small_button("Quitar").clicked() {
                                                    del_file = Some(fi);
                                                }
                                            });
                                        }
                                        if let Some(fi) = del_file {
                                            r.data.new_files.remove(fi);
                                            let _ = atomic_write_json(&r.path, &r.data);
                                            action = DetailsAction::RefreshNeeded;
                                        }
                                        if total_matching > limit {
                                            ui.label(format!(
                                                "  ... y {} archivos más (usa el filtro para acotar)",
                                                total_matching - limit
                                            ));
                                        }
                                        let mut del_reg = None;
                                        for (ri, reg_line) in r.data.reg_diff.iter().enumerate() {
                                            if !hq.is_empty() && !reg_line.to_lowercase().contains(&hq) {
                                                continue;
                                            }
                                            ui.horizontal(|ui| {
                                                let resp = ui.add(
                                                    egui::Label::new(
                                                        egui::RichText::new(format!("  [R] {}", reg_line)).monospace(),
                                                    )
                                                    .sense(egui::Sense::click()),
                                                );
                                                resp.context_menu(|ui| {
                                                    if ui.button("Copiar línea").clicked() {
                                                        ui.ctx().copy_text(reg_line.clone());
                                                        ui.close_menu();
                                                    }
                                                    if ui.button("Quitar del recibo").clicked() {
                                                        del_reg = Some(ri);
                                                        ui.close_menu();
                                                    }
                                                });
                                                if ui.small_button("Quitar").clicked() {
                                                    del_reg = Some(ri);
                                                }
                                            });
                                        }
                                        if let Some(ri) = del_reg {
                                            r.data.reg_diff.remove(ri);
                                            r.data.reg_lines_count = r.data.reg_diff.len();
                                            let _ = atomic_write_json(&r.path, &r.data);
                                            action = DetailsAction::RefreshNeeded;
                                        }
                                    });
                                }
                            }
                            if let Some(i) = deleted_idx {
                                m.receipts.remove(i);
                                m.expanded_receipts.remove(&i);
                                action = DetailsAction::RefreshNeeded;
                            }
                        }
                    });
                }
                DetailsTab::Manifest => {
                    egui::ScrollArea::vertical().max_height(350.0).show(ui, |ui| {
                        ui.monospace(&m.manifest_json);
                    });
                }
            }

            ui.add_space(10.0);
            ui.separator();
            ui.horizontal(|ui| {
                if m.is_inspect_mode {
                    if let Some(pack_path) = &m.pack_path {
                        if ui.button("Instalar este Paquete").clicked() {
                            action = DetailsAction::InstallPack(pack_path.clone());
                        }
                    }
                } else if let Some(idx) = m.product_index {
                    if ui.button("Exportar a .vstpack").clicked() {
                        action = DetailsAction::ExportProduct(idx);
                    }
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("Cerrar").clicked() {
                        action = DetailsAction::Close;
                    }
                });
            });
            let _ = wine_prefix;
        });

    if !is_open || matches!(action, DetailsAction::Close) {
        *modal = None;
    }
    action
}

pub fn show_manual_capture_modal(
    ctx: &egui::Context,
    modal: &mut Option<ManualCaptureModal>,
    products: &[PluginProduct],
) -> CaptureAction {
    let mut action = CaptureAction::None;
    let Some(m) = modal.as_mut() else {
        return action;
    };

    let mut is_open = true;
    egui::Window::new("Revisión de Cambios Capturados")
        .open(&mut is_open)
        .collapsible(false)
        .resizable(true)
        .default_size([740.0, 500.0])
        .show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.selectable_value(
                    &mut m.active_tab,
                    CaptureTab::Files,
                    format!("Archivos ({})", m.captured_files.len()),
                );
                ui.selectable_value(
                    &mut m.active_tab,
                    CaptureTab::Registry,
                    format!("Registro ({})", m.captured_reg.len()),
                );
            });
            ui.separator();

            match m.active_tab {
                CaptureTab::Files => {
                    ui.horizontal(|ui| {
                        ui.label("Filtrar:");
                        ui.text_edit_singleline(&mut m.file_search);
                        if ui.button("Marcar Todos").clicked() {
                            for item in &mut m.captured_files {
                                item.3 = true;
                            }
                        }
                        if ui.button("Desmarcar Todos").clicked() {
                            for item in &mut m.captured_files {
                                item.3 = false;
                            }
                        }
                        if ui.button("Invertir").clicked() {
                            for item in &mut m.captured_files {
                                item.3 = !item.3;
                            }
                        }
                        if ui.button("Abrir Carpeta").clicked() {
                            if let Some((path_str, _, _, _)) = m.captured_files.iter().find(|x| x.3) {
                                if let Some(parent) = Path::new(path_str).parent() {
                                    open_folder_in_fm(parent);
                                }
                            }
                        }
                        let sel_files = m.captured_files.iter().filter(|x| x.3).count();
                        ui.label(format!("{} / {} sel.", sel_files, m.captured_files.len()));
                    });
                    ui.add_space(6.0);
                    let q = m.file_search.to_lowercase();
                    egui::ScrollArea::vertical().max_height(300.0).show(ui, |ui| {
                        egui::Grid::new("cap_files_grid")
                            .striped(true)
                            .spacing([12.0, 6.0])
                            .show(ui, |ui| {
                                ui.strong("Sel");
                                ui.strong("Ruta del Archivo Capturado");
                                ui.strong("Tipo");
                                ui.strong("Tamaño");
                                ui.end_row();
                                for (p, kind, size, checked) in &mut m.captured_files {
                                    if !q.is_empty() && !p.to_lowercase().contains(&q) {
                                        continue;
                                    }
                                    ui.checkbox(checked, "");
                                    ui.monospace(p.as_str());
                                    ui.label(kind.as_str());
                                    ui.monospace(format_size(*size));
                                    ui.end_row();
                                }
                            });
                    });
                }
                CaptureTab::Registry => {
                    ui.horizontal(|ui| {
                        ui.label("Filtrar:");
                        ui.text_edit_singleline(&mut m.reg_search);
                        if ui.button("Marcar Todos").clicked() {
                            for item in &mut m.captured_reg {
                                item.2 = true;
                            }
                        }
                        if ui.button("Desmarcar Todos").clicked() {
                            for item in &mut m.captured_reg {
                                item.2 = false;
                            }
                        }
                        if ui.button("Invertir").clicked() {
                            for item in &mut m.captured_reg {
                                item.2 = !item.2;
                            }
                        }
                        let sel_reg = m.captured_reg.iter().filter(|x| x.2).count();
                        ui.label(format!("{} / {} sel.", sel_reg, m.captured_reg.len()));
                    });
                    ui.add_space(6.0);
                    let q = m.reg_search.to_lowercase();
                    egui::ScrollArea::vertical().max_height(300.0).show(ui, |ui| {
                        for (line, kind, checked) in &mut m.captured_reg {
                            if !q.is_empty() && !line.to_lowercase().contains(&q) {
                                continue;
                            }
                            ui.horizontal(|ui| {
                                ui.checkbox(checked, "");
                                ui.label(kind.as_str());
                                ui.monospace(line.as_str());
                            });
                        }
                    });
                }
            }

            ui.add_space(10.0);
            ui.separator();
            ui.horizontal(|ui| {
                ui.label("Plugin destino:");
                ui.text_edit_singleline(&mut m.target_product_name);
                egui::ComboBox::from_id_salt("cap_prod_combo")
                    .selected_text("Elegir existente")
                    .show_ui(ui, |ui| {
                        for p in products {
                            if ui.selectable_label(false, &p.name).clicked() {
                                m.target_product_name = p.name.clone();
                            }
                        }
                    });
            });
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui.button("✓ Asignar e Inyectar en ADN del Plugin").clicked() {
                    let files = m
                        .captured_files
                        .iter()
                        .filter(|x| x.3)
                        .map(|x| x.0.clone())
                        .collect();
                    let reg_lines = m
                        .captured_reg
                        .iter()
                        .filter(|x| x.2)
                        .map(|x| x.0.clone())
                        .collect();
                    let name = if m.target_product_name.trim().is_empty() {
                        String::from("manual_capture")
                    } else {
                        m.target_product_name.trim().to_string()
                    };
                    action = CaptureAction::Inject {
                        product_name: name,
                        files,
                        reg_lines,
                    };
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("Descartar Captura").clicked() {
                        action = CaptureAction::Discard;
                    }
                });
            });
        });

    if !is_open || !matches!(action, CaptureAction::None) {
        *modal = None;
    }
    action
}

pub enum ExportModalAction {
    None,
    Confirm {
        products: Vec<PluginProduct>,
        format: ExportFormat,
        separate_files: bool,
    },
    Cancel,
}

pub fn show_export_options_modal(
    ctx: &egui::Context,
    modal: &mut Option<ExportOptionsModal>,
) -> ExportModalAction {
    let mut action = ExportModalAction::None;
    let Some(m) = modal.as_mut() else {
        return action;
    };

    let mut open = true;
    egui::Window::new("Opciones de Exportación (.vstpack)")
        .open(&mut open)
        .collapsible(false)
        .default_width(420.0)
        .show(ctx, |ui| {
            ui.label(format!("Productos seleccionados: {}", m.products.len()));
            ui.add_space(8.0);
            ui.strong("Formato y compresión:");
            ui.radio_value(&mut m.format, ExportFormat::Zstd3, "Zstd Rápido (Nivel 3) [.vstpack.zst]");
            ui.radio_value(&mut m.format, ExportFormat::Zstd10, "Zstd Balanceado (Nivel 10) [.vstpack.zst]");
            ui.radio_value(&mut m.format, ExportFormat::Zstd19, "Zstd Máximo (Nivel 19) [.vstpack.zst]");
            ui.radio_value(&mut m.format, ExportFormat::Zip, "ZIP Universal [.vstpack]");
            ui.radio_value(&mut m.format, ExportFormat::Store, "Sin Compresión / Store [.vstpack]");
            ui.add_space(8.0);
            if m.products.len() > 1 {
                ui.checkbox(&mut m.separate_files, "Exportar cada plugin por separado en una carpeta");
            }
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                if ui.button("Iniciar Exportación...").clicked() {
                    action = ExportModalAction::Confirm {
                        products: m.products.clone(),
                        format: m.format.clone(),
                        separate_files: m.separate_files,
                    };
                }
                if ui.button("Cancelar").clicked() {
                    action = ExportModalAction::Cancel;
                }
            });
        });

    if !open || !matches!(action, ExportModalAction::None) {
        *modal = None;
    }
    action
}
