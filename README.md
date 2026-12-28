# Instrumentarium

Gestor multiplataforma de plugins VST3 / VST2 / CLAP / Standalone para **Linux (Wine)** y **Windows nativo**, escrito en **Rust** (`egui` / `eframe`), con respaldo en la nube mediante **GitHub Releases (Sources)**, empaquetado **`.vstpack`** con **ZIP64**, y un servidor **MCP** (`instrumentarium-mcp`) para integración con agentes de IA.

> La versión original en Python (`PyQt6`) fue movida a [`deprecated/instrumentarium.py`](deprecated/instrumentarium.py).

## Características principales

- **Escaneo nativo (PE/COFF):** detecta `VST3`, `VST2`, `CLAP` y apps `Standalone` en prefijos Wine (`~/.wine*`) o en Windows nativo (`C:\`), leyendo fabricante y versión desde los metadatos PE (`pelite`).
- **Instalador por lotes:** Drag & Drop de `.exe`, `.msi` (`msiexec`), `.vst3`, `.dll`, `.clap`, `.vstpack`, `.vstpack.zst` y archivos comprimidos (`.zip`, `.rar`, `.7z`, `.tar.*`). Detección automática de instaladores silenciosos (Inno Setup, NSIS, InstallShield).
- **Tracking ADN (Snapshot):** captura archivos creados/modificados y cambios del Registro (incluyendo `REG_BINARY` multilínea y conversión de `str(2):`/`str(7):` de Wine a `hex(2):`/`hex(7):` UTF-16LE válido para Windows).
- **Empaquetado `.vstpack` / `.vstpack.zst`:**
  - Soporte **ZIP64** para librerías y bancos > 4 GiB.
  - Compresión Zstd (`zstd3`, `zstd10`, `zstd19`), ZIP o Store (sin doble compresión cuando se usa Zstd).
  - Soporte para librerías en **unidades externas** (`external_drives/<X>/...`).
  - Rutas agnósticas de usuario (`users/User/...`) remapeadas automáticamente al restaurar en otro equipo/SO.
  - Carpeta temporal configurable desde el menú `⚙` (útil en discos `C:` con poco espacio).
  - Incluye `install_windows.bat` (con verificación de Administrador, copia dinámica de `drive_c` y `reg.exe import`) e `install_linux.sh`.
- **Sources en GitHub (Cloud Vault):**
  - Soporta repos públicos sin `gh` CLI (fallback HTTP con `curl`).
  - Soporta repos privados con `gh auth login` o pegando un **Personal Access Token** directamente en *Add Source* (también lee `GITHUB_TOKEN`/`GH_TOKEN`).
  - Normaliza URLs `https://github.com/owner/repo.git`, SSH y `owner/repo`.
  - División automática en partes (`<archivo>.part001`, `.part002`, ...) para superar el límite de 2 GiB por asset en GitHub Releases.
  - Guardado incremental de `catalog.json`, reintentos con backoff, cancelación segura y botón **Instalar Todos los Faltantes**.
- **Soporte nativo en Windows:** manifest UAC (`requireAdministrator`), ícono embebido, restauración directa sobre `C:\`, `reg.exe import`, `hosts` en `C:\Windows\System32\drivers\etc\hosts`, y ejecución sin ventanas de consola (`CREATE_NO_WINDOW`).
- **Servidor MCP (`instrumentarium-mcp`):** servidor JSON-RPC 2.0 sobre `stdio` para que una IA consulte, gestione Sources, empaquete e instale VSTs.

## Compilación

### Linux

```bash
cd instrumentarium-rs
cargo test
cargo build --release --bins
```

Binarios generados:
- `instrumentarium-rs/target/release/instrumentarium-rs` (GUI)
- `instrumentarium-rs/target/release/instrumentarium-mcp` (servidor MCP)

Para abrir la GUI:

```bash
./instrumentarium
```

### Windows (compilación cruzada desde Linux)

Requiere el target `x86_64-pc-windows-gnu` y `mingw-w64` (`x86_64-w64-mingw32-gcc` y `x86_64-w64-mingw32-windres`):

```bash
cd instrumentarium-rs
./build_windows.sh
```

También existe el script de Inno Setup [`instrumentarium-rs/windows/installer.iss`](instrumentarium-rs/windows/installer.iss) y el workflow de GitHub Actions [`.github/workflows/release.yml`](.github/workflows/release.yml) que compila Linux + Windows (incluyendo `Instrumentarium-Setup.exe`) y publica releases al crear tags `v*`.

## Servidor MCP (`instrumentarium-mcp`)

El servidor MCP expone **32 herramientas** vía `stdio` (JSON-RPC 2.0, protocolo `2024-11-05`) cubriendo el 100% de las capacidades de Instrumentarium:

| Categoría | Herramientas |
| :--- | :--- |
| **Sistema y Configuración (5)** | `get_system_info`, `get_config`, `set_config`, `list_wine_prefixes`, `set_active_prefix` |
| **Plugins, ADN y Standalone (10)** | `list_installed_plugins`, `get_plugin_details`, `delete_plugin`, `list_standalone_apps`, `launch_standalone`, `create_linux_bridge`, `capture_snapshot_start`, `capture_snapshot_finish`, `inject_manual_dna`, `remove_receipt` |
| **Instalación Local y VSTPacks (5)** | `install_local_file`, `export_vstpack`, `inspect_vstpack`, `restore_vstpack`, `merge_vstpacks` |
| **Sources Git / GitHub (8)** | `list_sources`, `add_source`, `remove_source`, `create_source_repo`, `get_source_catalog`, `check_source_updates`, `install_from_source`, `upload_to_source` |
| **Wine / Hosts / Reglas (4)** | `manage_hosts`, `manage_prefix_rules`, `run_winetricks`, `kill_wineserver` |

### Ejemplo de configuración (`mcp_config.json`)

```json
{
  "mcpServers": {
    "instrumentarium": {
      "command": "/ruta/a/instrumentarium-mcp",
      "args": []
    }
  }
}
```

En Windows:

```json
{
  "mcpServers": {
    "instrumentarium": {
      "command": "C:\\Program Files\\Instrumentarium\\instrumentarium-mcp.exe",
      "args": []
    }
  }
}
```
