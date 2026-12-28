# Roadmap de Instrumentarium (`instrumentarium-rs`)

Documento de estado, correcciones prioritarias y paridad funcional respecto a `instrumentarium.py`.

---

## 1. Estado actual (Hecho y verificado)

- **Compilación y tests:** `cargo test` pasa **4/4** pruebas unitarias y `cargo build --release` genera el binario nativo en `instrumentarium-rs/target/release/instrumentarium-rs` enlazado al acceso directo de KDE (`~/.local/share/applications/instrumentarium.desktop`).
- **Escaneo (`src/scanner.rs`):**
  - Detección de prefijos `~/.wine*`, runtime Wine (`wine --version`) y ejecutables Standalone en `Program Files` y `Program Files (x86)` (incluyendo `Synthesia.exe`).
  - Escaneo recursivo de `VST3`, `VST2` y `CLAP`, filtrando dependencias como `sqlite.dll` mediante `is_vst2_plugin_dll` (`pelite`).
  - Lectura de fabricante y versión desde recursos PE (`pelite`), con respaldo por carpeta padre.
  - Carga de **49/49** recibos `.vst_tracker/*.json` (`80/81` productos rastreados en `~/.wine-ableton`).
- **Tab 1 — Plugins Instalados (`src/main.rs`):**
  - Selector de prefijo + `Examinar...`, filtro multi-token, `Carpeta VST3`, `Carpeta VST2`, `Actualizar`.
  - Tabla de 7 columnas con lanzador `▶` para Standalone, menú contextual, doble clic y barra inferior.
- **Tab 2 — Instalador por Lotes (`src/main.rs`):**
  - `DropArea` con Drag & Drop nativo, extracción asíncrona (`.zip`, `.rar`, `.7z`, `.tar.*`), cola de 7 columnas, consola de logs, barra de progreso y persistencia de `silent_mode`.
- **Tab 3 — Migración & Respaldo (`src/pack.rs`):**
  - Exportación `.vstpack` y `.vstpack.zst` (`manifest.json`, `registry.reg`, `install_windows.bat`, `install_linux.sh`), restauración con validación Zip Slip + `wine regedit`, inspección modal y fusión (`merge_vstpacks`).
- **Tab 4 — Herramientas (`src/tools.rs`):**
  - `winecfg`, `regedit`, `uninstaller`, `cmd`, `wineserver -k`, gestor de `hosts` y lista de aplicaciones Standalone.
- **Modales (`src/dialogs.rs`):**
  - `show_live_help_modal`, `show_product_details_modal` y `show_manual_capture_modal`.

---

## 2. Fase A — Correcciones prioritarias (Bugs y rendimiento)

- [x] **A1. Instalación de `.msi` con `msiexec`:** en `install_queue_item` (`src/main.rs`), ejecutar archivos `.msi` con `wine msiexec /i <archivo.msi>` (y `/qn` en modo silencioso) en lugar de `wine <archivo.msi>`.
- [x] **A2. Argumentos CLI (`%F` desde KDE/Dolphin):** leer `std::env::args().skip(1)` en `main()` para encolar archivos pasados al abrir Instrumentarium desde el sistema.
- [x] **A3. Pre-indexación de `.vst_tracker` (`O(F + P)`):** reemplazar la búsqueda lineal en `receipts_for_product` (`~15.6s` en debug sobre ~150,000 rutas) por un índice `HashMap` construido una sola vez en `scan_installed_plugins` para bajar el escaneo a **~1.4s** en debug.
- [x] **A4. Matching de `KROSS2 Plug-In Editor` y nombres compuestos:** mejorar la coincidencia por tokens/palabras clave del nombre cuando el recibo no comparte el mismo prefijo exacto (`81/81` plugins rastreados).
- [x] **A5. Snapshot de ADN asíncrono:** mover `take_prefix_snapshot` y `diff_prefix_snapshot` a un hilo en segundo plano (`mpsc`) para no congelar la UI al iniciar o finalizar la captura manual.
- [x] **A6. Confirmación al cerrar con workers activos:** impedir cierre accidental o advertir al usuario en `ViewportCommand::CancelClose` si `worker_active` es `true`.
- [x] **A7. Limpieza de warnings:** resolver el warning `dead_code` de `diff_and_save_dna` en `src/tools.rs` (0 warnings).

---

## 3. Fase B — Paridad funcional pendiente (vs `instrumentarium.py`)

- [x] **B1. Auto-enlace a Ableton / Linux (`Auto-Bridge`):** creación automática de symlinks hacia `~/.vst`, `~/.vst3` y `~/.clap` con soporte de `bridges.json`.
- [x] **B2. Mejoras en Tab 2 (Instalador):**
  - Botón explícito **Reintentar / Forzar** para elementos omitidos o ya instalados.
  - Soporte para encolar/extraer archivos comprimidos encontrados dentro de **Agregar Carpeta...**.
- [x] **B3. Opciones avanzadas de exportación (`ExportOptionsDialog`):**
  - Selector de formato y nivel: Zstd (niveles 3, 10, 19), ZIP y Store.
  - Opción de exportar **Por Separado** vs **Juntos**.
- [x] **B4. Árbol desplegable en `Historial ADN`:**
  - Vista jerárquica por recibo con *Desplegar Todo* / *Colapsar Todo* y borrado individual de entradas de registro.
- [x] **B5. Gestor de Winetricks y Kits (`PrefixSettingsDialog`):**
  - Instalación guiada de fuentes (Synthesia/Corefonts), kit esencial de producción musical y paquete personalizado.
- [x] **B6. Reglas de Prefijo y Hosts avanzado:**
  - `PrefixRulesManagerDialog` (excepciones de prefijo por aplicación).
  - Modo Offline (bloqueo total de red) e importación de reglas desde `.bat`/`.cmd`/`.txt` en `Bloqueo de hosts`.
