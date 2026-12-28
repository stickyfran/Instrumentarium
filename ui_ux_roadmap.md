# Roadmap de Interfaz y Claridad (UI/UX) — Instrumentarium (`instrumentarium-rs`)

Plan enfocado en hacer la interfaz más limpia, legible, rápida de entender y libre de fricciones, manteniendo el diseño nativo en `eframe`/`egui`.

---

## Diagnóstico actual (principales fricciones detectadas)

1. **Información y botones duplicados:** el prefijo Wine aparece tanto en el header superior como en el combo de la pestaña *Instalados*; las acciones de un plugin se repiten en 3 lugares (barra inferior, inspector derecho y menú contextual).
2. **Tablas densas sin jerarquía visual:** `egui::Grid` no fija encabezados, no alinea números a la derecha y cada celda actúa como un `selectable_label` independiente. Las suites grandes (FabFilter, Ozone 11, SoundToys) ocupan 15–20 filas casi idénticas.
3. **Interacciones ocultas:** en la cola del instalador, omitir un ítem depende de un doble clic sin indicador visual (confundible con "ejecutar").
4. **Feedback disperso:** el progreso, la cancelación y los logs viven separados según la pestaña; los errores aparecen como texto plano gris en el footer.
5. **Contraste y acento uniformes:** todos los botones (primarios, secundarios y destructivos como *Eliminar*) se ven iguales, lo que obliga a leer cada etiqueta antes de hacer clic.

---

## Fase 1 — Limpieza visual y jerarquía (Alto impacto, bajo esfuerzo)

Objetivo: reducir ruido visual en la pantalla principal y hacer obvia cada acción.

- [x] **1.1 Unificar la barra superior (Header compacto):**
  - Integrar el selector de **Prefijo Wine** (`ComboBox` + `Examinar...`) directamente en el header superior y eliminarlo del cuerpo de *Instalados*.
  - Mostrar el runtime de Wine como un badge discreto a la derecha junto al botón de ayuda de Ableton Live.
- [x] **1.2 Paleta semántica y jerarquía de botones (`src/theme.rs`):**
  - Centralizar colores semánticos (`ACCENT`, `SUCCESS`, `WARNING`, `DANGER`, `MUTED`, `SURFACE`).
  - Estilizar **acciones primarias** (ej. *Instalar Todo*, *Descargar e Instalar*, *Subir a Source*) con relleno acento.
  - Estilizar **acciones destructivas** (ej. *Eliminar definitivamente*, *Detener Wine*) en rojo suave con borde de alerta.
  - Renderizar formatos (`VST3`, `VST2`, `CLAP`, `Standalone`) y estados (`✓ Instalado`, `Bundle`, `N partes`) como **badges/píldoras** redondeadas con color propio.
- [x] **1.3 Eliminar acciones duplicadas en la barra inferior:**
  - Dejar las acciones de **un solo plugin** únicamente en el Inspector derecho y el menú contextual.
  - Reservar la barra inferior para acciones globales/de lote (*Capturar Cambios Manuales*, *Instalar Pack local* y acciones sobre selección múltiple).
- [x] **1.4 Checkbox explícito en la Cola del Instalador:**
  - Reemplazar el doble clic oculto por una columna de checkbox `[✓]` para incluir/omitir cada archivo.
  - Colorear la columna `Estado` (`Pendiente`, `Instalando...`, `✓ Completado`, `✓ Ya Instalado`, `Error`, `Omitido`) y mostrar tooltip con el motivo en caso de error.

---

## Fase 2 — Claridad de Plugins, Bundles y Sources

Objetivo: que el usuario entienda de un vistazo qué tiene instalado, a qué suite pertenece y de qué Source vino.

- [x] **2.1 Vista agrupable por Suite / Bundle en la tabla principal:**
  - Agregar toggle **"Agrupar bundles"** junto al buscador.
  - Colapsar suites en una fila cabecera (`▾ FabFilter · 20 plugins · 412 MB`) desplegable para inspeccionar cada módulo sin saturar el listado de 80+ filas.
- [x] **2.2 Enriquecer el sidebar de Sources:**
  - Mostrar por cada Source: icono de visibilidad (privado/público), contador de plugins en caché (`14`) y badge de estado (`3 nuevos` / `✓ al día` / `cargando...`).
  - Separar claramente la acción **"+ Agregar repo existente"** de **"+ Nuevo Backup Repo"** dentro del modal *Add Source* con tarjetas visuales.
- [x] **2.3 Multi-selección en la pantalla principal:**
  - Permitir marcar varios plugins locales con checkboxes para: **Subir selección a Source**, **Exportar a `.vstpack`** o **Enlazar a Linux** en un solo clic.
- [x] **2.4 Mejorar el Inspector derecho:**
  - Reorganizar en tarjetas compactas: *Resumen* (badges de formato, tamaño propio vs suite, Source origen con enlace rápido a esa Source), *Acciones rápidas* y *ADN* (recibos + archivos + registro colapsables sin tener que abrir el modal para consultas rápidas).

---

## Fase 3 — Tablas modernas y Feedback en tiempo real

Objetivo: navegación fluida y visibilidad total de cualquier operación en segundo plano.

- [ ] **3.1 Tablas con encabezados fijos y columnas redimensionables:**
  - Evaluar `egui_extras::TableBuilder` (o layout de anchos proporcionales) para sticky headers, selección de fila completa con hover uniforme, truncado con elipsis (`…`) + tooltip completo y alineación a la derecha en `Versión` y `Tamaño`.
- [x] **3.2 Centro de Actividad global en el Footer:**
  - Mostrar barra de progreso, paso actual y botón **Cancelar** directamente en el footer (visible desde cualquier pestaña).
  - Agregar botón **"Logs (N)"** en el footer que despliegue un panel inferior colapsable con filtro por nivel (Info / Aviso / Error) y botón *Copiar logs*.
- [x] **3.3 Notificaciones Toast:**
  - Mostrar avisos flotantes temporales (3–5 s) en la esquina inferior derecha al completar operaciones (`✓ 5 plugins instalados`, `✓ Copiado al portapapeles`, `⚠ Error de conexión con gh`).

---

## Fase 4 — Estados vacíos, accesibilidad y atajos

Objetivo: pulido final de experiencia de uso diaria.

- [x] **4.1 Estados vacíos guiados (Empty States):**
  - **Sin Sources:** mensaje claro + botón destacado *"+ Conectar / Crear primera Source en GitHub"*.
  - **`gh` sin autenticar:** tarjeta con el comando `gh auth login` y botón *Copiar comando* + *Reintentar*.
  - **Filtro sin resultados:** mostrar *"Sin coincidencias para '...'"* con botón directo **"Limpiar filtros"**.
  - **Cola vacía:** `DropArea` más amplia con iconos/extensiones soportadas (`.exe`, `.msi`, `.vst3`, `.dll`, `.clap`, `.vstpack.zst`, `.zip/.rar/.7z`).
- [x] **4.2 Atajos de teclado:**
  - `Ctrl+F`: enfocar el buscador de la vista actual.
  - `F5`: refrescar escaneo local o catálogo de la Source activa.
  - `Esc`: cerrar el modal abierto o limpiar la búsqueda.
  - `Enter` / `Delete` en la tabla: abrir Detalles / solicitar eliminación.
- [x] **4.3 Preferencias de apariencia (persistidas en `AppConfig`):**
  - Selector de tema: *Graphite Oscuro* (actual), *Claro* y *Alto Contraste*.
  - Escala de interfaz (`90%`, `100%`, `115%`, `125%`) para pantallas HiDPI o monitores chicos.

---

## Orden recomendado de ejecución

| Prioridad | Ítems | Resultado visible inmediato |
| :---: | :--- | :--- |
| **1** | Fase 1 (1.1 → 1.4) | Pantalla más limpia, botones distinguibles, cola del instalador sin confusiones |
| **2** | Fase 2 (2.1 → 2.2) | Listado mucho más corto agrupando suites y sidebar de Sources más informativo |
| **3** | Fase 3 (3.2 → 3.3) | Progreso/cancelación/toasts visibles desde cualquier pestaña |
| **4** | Fase 2.3–2.4, Fase 3.1 y Fase 4 | Multi-selección, tablas con sticky headers, atajos y temas |
