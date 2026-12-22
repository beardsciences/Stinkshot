//! Spanish strings for settings_ui.rs. Missing keys fall back to English.

pub fn get(key: &str) -> Option<&'static str> {
    Some(match key {
        "settings.language" => "Idioma",
        "settings.language.system" => "Predeterminado del sistema",
        "settings.theme" => "Tema",
        "settings.nav.general" => "General",
        "settings.nav.hotkeys" => "Atajos de teclado",
        "settings.nav.capture" => "Captura",
        "settings.nav.editor" => "Editor",
        "settings.nav.recording" => "Grabación",
        "settings.nav.history" => "Historial",
        "settings.nav.privacy" => "Privacidad",
        "settings.nav.about" => "Acerca de",
        "settings.custom" => "Personalizado",
        "settings.open_history_tip" => "Abrir historial (Ctrl+H)",
        "settings.search.hint" => "Buscar configuración",
        "settings.search.clear" => "Borrar búsqueda",
        "settings.search.none" => "Ninguna opción coincide",
        "settings.search.kw.general" => "preferencias opciones inicio apariencia",
        "settings.search.kw.hotkeys" => "atajos teclado teclas accesos directos combinaciones",
        "settings.search.kw.capture" => "captura de pantalla recorte",
        "settings.search.kw.editor" => "anotar anotaciones marcas dibujo",
        "settings.search.kw.recording" => "video grabación de pantalla",
        "settings.search.kw.history" => "biblioteca capturas",
        "settings.search.kw.privacy" => "seguridad red",
        "settings.search.kw.help" => "recorrido guía tutorial",
        "settings.search.kw.about" => {
            "versión información actualizar actualización actualizaciones buscar nueva"
        }
        "settings.fps" => "{n} FPS",
        "settings.hotkeys.snip_turning_off" => "Desactivando\u{2026}",
        "settings.hotkeys.snip_turning_on" => "Activando\u{2026}",
        "settings.hotkeys.snip_active" => "Activo",
        "settings.hotkeys.prtsc_unbound" => {
            "Ningún atajo usa Print Screen, así que la Herramienta Recortes la conserva."
        }
        "settings.hotkeys.chord_snip" => "Recorte (Herramienta Recortes)",
        "settings.hotkeys.chord_record" => "Grabación (Herramienta Recortes)",
        "settings.hotkeys.snipping_tool" => "Abre la Herramienta Recortes.",
        "settings.hotkeys.chord_opens" => "Abre Stinkshot ({action}).",
        "settings.hotkeys.also_used" => "También lo usa: {list}.",
        "settings.hotkeys.record_alt" => "También {key}.",
        "settings.hotkeys.press_keys" => "Presiona las teclas\u{2026}",
        "settings.hotkeys.check_again" => "Comprobar de nuevo",
        "settings.hotkeys.still_in_use" => "Sigue en uso.",
        "settings.hotkeys.no_change" => "Sin cambios.",
        "settings.hotkeys.in_use_many" => {
            "Otro programa usa {n} atajos. Ciérralo o elige otras teclas."
        }
        "settings.capture.example_title" => "Página de ejemplo",
        "settings.capture.pattern.desc" => "Ejemplo: {preview}",
        "settings.capture.pattern.tokens_name" => "Marcadores del nombre",
        "settings.capture.pattern.tokens" => {
            "{yyyy} {MM} {dd}  Fecha\n{HH} {mm} {ss} {fff}  Hora\n{app} {title}  App y ventana de origen\n{w} {h}  Tamaño en píxeles"
        }
        "settings.recording.device_missing" => "{name} (no encontrado)",
        "settings.history.forever" => "Siempre",
        "settings.history.no_limit" => "Sin límite",
        "settings.history.one_day" => "1 día",
        "settings.history.days" => "{n} días",
        "settings.history.one_week" => "1 semana",
        "settings.history.one_month" => "1 mes",
        "settings.history.months" => "{n} meses",
        "settings.history.one_year" => "1 año",
        "settings.history.gb" => "{gb} GB",
        "settings.history.folder.desc" => "{path}",
        "settings.history.ocr.desc" => "Sin conexión.",
        "settings.history.ocr.add_language" => "Agregar un idioma",
        "settings.history.ocr.desc_missing" => {
            "Requiere un idioma de Windows con reconocimiento de texto."
        }
        "settings.history.stats" => "{count} capturas, {size} en uso.",
        "settings.history.stats_one" => "1 captura, {size} en uso.",
        "settings.open_history" => "Abrir historial",
        "settings.general.start_with_windows" => "Iniciar con Windows",
        "settings.general.start_with_windows.desc" => "Se inicia en la bandeja.",
        "settings.general.start_with_windows.blocked" => {
            "Está desactivado en la lista de aplicaciones de inicio de Windows."
        }
        "settings.general.start_with_windows.open" => "Abrir aplicaciones de inicio",
        "settings.general.explorer" => "Menú contextual del Explorador",
        "settings.general.explorer.desc" => {
            "Añade Editar con Stinkshot a las imágenes. Windows 11 lo muestra en Mostrar más opciones."
        }
        "settings.theme.dark" => "Oscuro",
        "settings.theme.light" => "Claro",
        "settings.theme.system" => "Predeterminado del sistema",
        "settings.general.accent" => "Color de énfasis",
        "settings.general.accent.desc" => {
            "Botones, selección, la barra de grabación y las ondas de los clics."
        }
        "settings.general.windows_accent" => "Énfasis de Windows",
        "settings.general.after_capture" => "Después de una captura",
        "settings.general.copy" => "Copiar al portapapeles",
        "settings.general.toast" => "Mostrar notificación",
        "settings.general.toast_duration" => "Duración de la notificación",
        "settings.general.toast_duration.desc" => "Pasar el puntero por encima pausa el tiempo.",
        "settings.general.sound" => "Reproducir sonido",
        "settings.general.hide_capture" => "Ocultar Stinkshot en las capturas",
        "settings.general.hide_capture.desc" => {
            "El editor, las notificaciones y la barra de grabación, también en las grabaciones."
        }
        "settings.general.pins" => "Capturas fijadas",
        "settings.general.pin_task_view" => "Mostrar fijadas en la Vista de tareas",
        "settings.general.pin_task_view.desc" => {
            "Muestra las capturas fijadas en Alt+Tab, la Vista de tareas y la barra de tareas."
        }
        "settings.general.pin_toolbar" => "Mostrar siempre la barra de herramientas",
        "settings.general.pin_toolbar.desc" => "Desactivado: la barra aparece al pasar el puntero.",
        "settings.hotkeys.integration" => "Integración con Windows",
        "settings.hotkeys.replace_snip" => "Reemplazar la Herramienta Recortes",
        "settings.hotkeys.replace_snip.desc" => {
            "Win+Shift+S, Win+Shift+R y Print Screen abren Stinkshot."
        }
        "settings.hotkeys.printscreen" => "Usar la tecla Print Screen",
        "settings.hotkeys.printscreen.locked" => "Lo controla Reemplazar la Herramienta Recortes.",
        "settings.hotkeys.printscreen.desc" => {
            "Print Screen abre Stinkshot en lugar de la Herramienta Recortes."
        }
        "settings.hotkeys.shortcuts" => "Acciones",
        "settings.hotkeys.clear" => "Quitar",
        "settings.hotkeys.chord_fixed" => "Lo define Windows.",
        "settings.hotkeys.help" => "Esc cancela, Backspace lo quita.",
        "settings.hotkeys.reset" => "Restablecer atajos",
        "settings.capture.cursor" => "Incluir el puntero del mouse",
        "settings.capture.cursor.desc" => "No se usa en el editor con Puntero movible activado.",
        "settings.capture.cursor_object" => "Puntero movible",
        "settings.capture.cursor_object.desc" => "Muévelo o elimínalo en el editor.",
        "settings.capture.snap" => "Ajustar a ventanas y elementos",
        "settings.capture.snap.desc" => {
            "Haz clic en una ventana o elemento resaltado para capturarlo."
        }
        "settings.capture.loupe" => "Lupa",
        "settings.capture.loupe.desc" => {
            "Coordenadas y color bajo el puntero mientras seleccionas."
        }
        "settings.capture.key_hints" => "Mostrar atajos",
        "settings.capture.open_editor" => {
            "Abrir en el editor las capturas de ventana y de pantalla completa"
        }
        "settings.capture.open_editor.desc" => {
            "Desactivado: se guardan de inmediato. Editar en la notificación las abre."
        }
        "settings.capture.after_region" => "Después de seleccionar una región",
        "settings.capture.after_region.desc" => "Ctrl+C siempre copia.",
        "settings.capture.after_region.annotate" => "Anotar sin abrir ventana",
        "settings.capture.after_region.window" => "Abrir el editor con Enter",
        "settings.capture.after_region.instant" => "Abrir el editor de inmediato",
        "settings.capture.window" => "Captura de ventana",
        "settings.capture.beautify_window" => "Embellecer capturas de ventana",
        "settings.capture.beautify_window.desc" => {
            "Las enmarca con la configuración de Embellecer del editor."
        }
        "settings.capture.saving" => "Al guardar",
        "settings.capture.format" => "Formato de imagen",
        "settings.capture.format.desc" => {
            "PNG conserva la transparencia. JPEG y WebP ocupan menos."
        }
        "settings.capture.jpeg_quality" => "Calidad de JPEG",
        "settings.capture.pattern" => "Patrón del nombre de archivo",
        "settings.capture.scrolling" => "Captura con desplazamiento",
        "settings.capture.max_height" => "Altura máxima",
        "settings.capture.delay" => "Región con retraso",
        "settings.capture.delay.desc" => "Segundos de espera antes de congelar la pantalla.",
        "settings.capture.scroll_from_top" => "Empezar desde arriba",
        "settings.capture.scroll_delay" => "Espera mínima entre desplazamientos",
        "settings.capture.scroll_delay.desc" => {
            "Si una página está cargando, la espera se alarga sola."
        }
        "settings.editor.defaults" => "Valores predeterminados",
        "settings.editor.color" => "Color inicial",
        "settings.editor.color.desc" => {
            "Cada herramienta recuerda su último color. Cambiar este los restablece todos."
        }
        "settings.editor.stroke" => "Grosor del trazo",
        "settings.editor.stroke.desc" => "Líneas, flechas y formas.",
        "settings.editor.font_size" => "Tamaño de fuente",
        "settings.editor.blur" => "Radio de desenfoque",
        "settings.editor.pixelate" => "Tamaño del pixelado",
        "settings.editor.palette" => "Paleta",
        "settings.editor.palette_colors" => "Colores de la paleta",
        "settings.editor.palette_colors.desc" => {
            "Haz clic derecho en un color, o presiona Supr sobre él, para quitarlo."
        }
        "settings.editor.add" => "Agregar color",
        "settings.editor.reset" => "Restablecer",
        "settings.recording.video" => "Video",
        "settings.recording.fps" => "Fotogramas por segundo",
        "settings.recording.fps.desc" => "120 FPS requiere codificación por hardware.",
        "settings.recording.bitrate" => "Calidad",
        "settings.recording.quality.standard" => "Estándar",
        "settings.recording.quality.high" => "Alta",
        "settings.recording.quality.max" => "Máxima",
        "settings.recording.mbps" => "{n} Mbps",
        "settings.recording.countdown" => "Cuenta regresiva",
        "settings.recording.countdown.desc" => "Con 0 empieza de inmediato.",
        "settings.recording.clicks" => "Mostrar clics del mouse",
        "settings.recording.keys" => "Mostrar teclas presionadas",
        "settings.recording.keys.desc" => {
            "Solo atajos, nunca texto escrito. Se oculta en campos de contraseña."
        }
        "settings.recording.audio_webcam" => "Audio y cámara web",
        "settings.recording.system_audio" => "Audio del sistema",
        "settings.recording.mic" => "Micrófono",
        "settings.recording.default_device" => "Dispositivo predeterminado",
        "settings.recording.mic_device" => "Dispositivo de micrófono",
        "settings.recording.mic_device.desc" => "El predeterminado sigue al de Windows.",
        "settings.recording.scanning" => "Buscando dispositivos\u{2026}",
        "settings.recording.webcam" => "Burbuja de cámara web",
        "settings.recording.webcam_device" => "Dispositivo de cámara web",
        "settings.recording.webcam_size" => "Tamaño de la cámara web",
        "settings.recording.refresh" => "Actualizar dispositivos",
        "settings.recording.gif" => "Exportar GIF",
        "settings.recording.gif_fps" => "Fotogramas por segundo del GIF",
        "settings.recording.gif_width" => "Ancho máximo del GIF",
        "settings.history.folder" => "Carpeta del historial",
        "settings.history.use_default" => "Usar la predeterminada",
        "settings.open" => "Abrir",
        "settings.history.choosing" => "Eligiendo\u{2026}",
        "settings.history.change" => "Cambiar",
        "settings.history.open_failed" => "No se pudo abrir la carpeta",
        "settings.history.open_failed.hint" => {
            "Windows no pudo abrir esa carpeta. Revisa que todavía existe."
        }
        "settings.history.ocr" => "Indexar texto para buscar",
        "settings.history.keep" => "Conservar capturas durante",
        "settings.history.keep.desc" => "Las capturas más antiguas se eliminan para siempre.",
        "settings.history.limit" => "Límite de almacenamiento",
        "settings.history.limit.desc" => {
            "Al superar este tamaño, las más antiguas se eliminan para siempre."
        }
        "settings.history.pending" => {
            "Al aplicar esto, se eliminarán permanentemente {n} capturas ({size}). Las destacadas se conservan."
        }
        "settings.history.pending_one" => {
            "Al aplicar esto, se eliminará permanentemente 1 captura ({size}). Las destacadas se conservan."
        }
        "settings.history.pending_none" => "Ahora mismo no se eliminaría nada.",
        "settings.history.pending_checking" => "Contando capturas\u{2026}",
        "settings.history.pending_failed" => "No se pudo contar lo que se eliminaría.",
        "settings.history.apply" => "Aplicar",
        "settings.history.cancel" => "Cancelar",
        "settings.history.originals" => "Conservar originales editables",
        "settings.history.originals.desc" => "Los píxeles ocultos nunca se guardan.",
        "settings.privacy.clipboard_history" => "Agregar las copias al historial del portapapeles",
        "settings.privacy.clipboard_history.desc" => {
            "Permite que Win+V guarde lo que copia Stinkshot."
        }
        "settings.about.source" => "Código fuente",
        "settings.about.copied" => "Copiado",
        "settings.about.copy_link" => "Copiar enlace",
        "settings.about.link_failed" => "No se pudo abrir el enlace",
        "settings.about.link_failed.hint" => {
            "Windows no pudo abrir el navegador. Revisa que hay un navegador predeterminado."
        }
        "settings.about.copy_failed" => "No se pudo copiar",
        "settings.about.updates" => "Actualizaciones",
        "settings.about.update.toggle" => "Buscar actualizaciones",
        "settings.about.update.toggle.desc" => "Consulta stinkshot.com una vez al día.",
        "settings.about.update.store" => "Las actualizaciones llegan desde Microsoft Store",
        "settings.about.update.up_to_date" => "Al día",
        "settings.about.update.checking" => "Comprobando\u{2026}",
        "settings.about.update.failed" => "Falló la última comprobación",
        "settings.about.update.never" => "Sin comprobar",
        "settings.about.update.just_now" => "hace un momento",
        "settings.about.update.min_ago" => "hace {n} min",
        "settings.about.update.h_ago" => "hace {n} h",
        "settings.about.update.days_ago" => "hace {n} días",
        "settings.about.update.day_ago" => "hace 1 día",
        "settings.about.update.last_checked" => "Última comprobación: {ago}.",
        "settings.about.update.check_now" => "Comprobar ahora",
        "settings.about.update.ready" => "Stinkshot {tag} está disponible",
        "settings.about.update.ready.desc" => "Se instala y reinicia Stinkshot.",
        "settings.about.update.waits.desc" => {
            "Se instala cuando termines tu captura, grabación o edición."
        }
        "settings.about.update.page.desc" => "Copia portátil: descárgala desde el sitio web.",
        "settings.about.update.whats_new" => "Novedades",
        "settings.about.update.update_now" => "Actualizar ahora",
        "settings.about.update.download" => "Descargar",
        "settings.about.update.downloading" => "Descargando\u{2026} {pct}%",
        "settings.about.update.waits" => "En espera\u{2026}",
        "settings.about.update.installing" => "Instalando\u{2026}",
        "settings.about.project" => "Proyecto",
        "settings.about.troubleshooting" => "Solución de problemas",
        "settings.about.diagnostics.tip" => {
            "Registro y datos del PC. Sin imágenes ni títulos de ventanas."
        }
        "settings.about.detailed" => "Registro detallado",
        "settings.about.detailed.desc" => "Se apaga a las 24 horas.",
        "settings.about.detailed.on" => "Activado hasta {time}. Se apaga solo.",
        "settings.about.diagnostics.save" => "Guardar diagnóstico",
        "settings.about.report" => "Reportar un problema",
        "settings.about.report.desc" => "Adjunta el archivo de diagnóstico.",
        "settings.about.report.open" => "Ver problemas",
        "settings.nav.help" => "Ayuda",
        "settings.help.tour" => "Recorrido",
        "settings.help.show_tour" => "Ver recorrido",
        "settings.help.hotkeys" => "Atajos globales",
        "settings.help.change_hotkeys" => "Cambiar atajos",
        "settings.help.editor" => "Atajos del editor",
        "settings.help.editor.desc" => "Presiona F1 o ? en el editor para ver esta lista.",
        "settings.help.tray" => "Icono de la bandeja",
        "settings.help.tray.click" => "Clic",
        "settings.help.tray.click.what" => "Capturar una región",
        "settings.help.tray.dbl" => "Doble clic",
        "settings.help.tray.dbl.what" => "Abrir historial",
        "settings.help.tray.right" => "Clic derecho",
        "settings.help.tray.right.what" => "Todos los modos de captura y la configuración",
        "settings.help.files" => "Ubicación de los archivos",
        "settings.help.captures" => "Capturas",
        "settings.help.settings_file" => "Archivo de configuración",
        "settings.help.log" => "Registro",
        "settings.help.open" => "Abrir",
        "settings.help.show" => "Mostrar",
        "settings.help.open_failed" => "No se pudo abrir",
        "settings.help.open_failed.hint" => "Windows no pudo abrirlo. Revisa que la ruta existe.",
        _ => return None,
    })
}
