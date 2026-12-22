//! Spanish strings for history_ui.rs. Missing keys fall back to English.

pub fn get(key: &str) -> Option<&'static str> {
    Some(match key {
        "history.search.hint" => "Buscar capturas",
        "history.search.clear" => "Borrar búsqueda",
        "history.delete.title" => "¿Eliminar esta captura?",
        "history.date.filter" => "Filtro de fecha",
        "history.date.any" => "Cualquier fecha",
        "history.date.today" => "Hoy",
        "history.date.week" => "Últimos 7 días",
        "history.date.month" => "Últimos 30 días",
        "history.date.year" => "Últimos 365 días",
        "history.date.today_at" => "Hoy {time}",
        "history.date.yesterday_at" => "Ayer {time}",
        "history.month.1" => "ene",
        "history.month.2" => "feb",
        "history.month.3" => "mar",
        "history.month.4" => "abr",
        "history.month.5" => "may",
        "history.month.6" => "jun",
        "history.month.7" => "jul",
        "history.month.8" => "ago",
        "history.month.9" => "sept",
        "history.month.10" => "oct",
        "history.month.11" => "nov",
        "history.month.12" => "dic",
        "history.date.month_day" => "{day} {month}",
        "history.date.month_day_year" => "{day} {month} {year}",
        "history.time.am" => "a. m.",
        "history.time.pm" => "p. m.",
        "history.app.unknown" => "Desconocida",
        "history.item.fallback" => "Captura",
        "history.empty.title" => "Aún no hay capturas",
        "history.empty.hint_tray" => "Usa el botón de abajo o el icono de la bandeja.",
        "history.empty.hint_key" => "Presiona {key} para capturar una región.",
        "history.empty.capture" => "Capturar una región",
        "history.nomatch.title" => "Nada coincide",
        "history.nomatch.body" => "Prueba otras palabras o borra los filtros.",
        "history.clear_filters" => "Borrar filtros",
        "history.retention.day" => "1 día",
        "history.retention.days" => "{n} días",
        "history.retention.days_and_size" => "{days} \u{b7} {size} \u{b7} {used} en uso",
        "history.retention.days_only" => "{days} \u{b7} {used} en uso",
        "history.retention.size_only" => "{size} \u{b7} {used} en uso",
        "history.retention.everything" => "Se conserva todo \u{b7} {used} en uso",
        "history.retention.tip" => "Cambiar cuánto se guarda el historial",
        "history.results.one" => "1 captura",
        "history.results.many" => "{n} capturas",
        "history.results.match_one" => "1 captura coincide con \u{201c}{q}\u{201d}",
        "history.results.match_many" => "{n} capturas coinciden con \u{201c}{q}\u{201d}",
        "history.act.edit" => "Editar",
        "history.act.pin" => "Fijar en pantalla",
        "history.act.add_to_canvas" => "Agregar al lienzo",
        "history.act.copy_image" => "Copiar imagen",
        "history.act.copy_file" => "Copiar archivo",
        "history.act.copy_text" => "Copiar texto",
        "history.act.print" => "Imprimir",
        "history.act.open" => "Abrir",
        "history.act.play" => "Reproducir",
        "history.act.reveal" => "Mostrar en la carpeta",
        "history.act.star" => "Destacar",
        "history.act.unstar" => "Quitar de destacadas",
        "history.act.delete" => "Eliminar\u{2026}",
        "history.act.no_ocr" => "Requiere un idioma de Windows con reconocimiento de texto",
        "history.act.no_text" => "No se encontró texto",
        "history.act.images_only" => "Solo imágenes",
        "history.error.load" => "No se pudo leer el índice del historial. {why}",
        "history.error.load_fix" => {
            "Reinicia Stinkshot. Si sigue pasando, elige otra carpeta de historial en Configuración."
        }
        "history.nav.all" => "Todas las capturas",
        "history.nav.starred" => "Destacadas",
        "history.nav.recordings" => "Grabaciones",
        "history.nav.source_app" => "Aplicación de origen",
        "history.nav.settings" => "Abrir configuración",
        "history.nav.settings_tip" => "Abrir configuración ({key})",
        "history.open_folder" => "Abrir carpeta",
        "history.no_ocr" => {
            "La búsqueda por texto requiere un idioma de Windows con reconocimiento de texto."
        }
        "history.no_ocr.add" => "Agregar un idioma",
        "history.folder_error.title" => "No se pudo abrir la carpeta",
        "history.folder_error.fix" => {
            "Windows no pudo abrir la carpeta del historial. Revísala en Configuración > Historial."
        }
        "history.delete.body" => {
            "El archivo va a la Papelera de reciclaje. Enter elimina, Esc lo conserva."
        }
        "history.delete.body_starred" => {
            "Está destacada. El archivo va a la Papelera de reciclaje. Enter elimina, Esc lo conserva."
        }
        "history.multi.count" => "{n} seleccionadas",
        "history.multi.copy" => "Copiar archivos",
        "history.multi.star" => "Destacar todas",
        "history.multi.unstar" => "Quitar estrellas",
        "history.multi.delete.title" => "¿Eliminar {n} capturas?",
        "history.multi.delete.body" => {
            "Los archivos van a la Papelera de reciclaje. Enter elimina, Esc los conserva."
        }
        "history.multi.delete.body_starred" => {
            "{n} están destacadas. Los archivos van a la Papelera de reciclaje. Enter elimina, Esc los conserva."
        }
        "history.delete.cancel" => "Cancelar",
        "history.delete.confirm" => "Eliminar",
        "history.thumb.unavailable" => "Vista previa no disponible",
        "history.mode.window" => "Ventana",
        "history.mode.fullscreen" => "Pantalla completa",
        "history.mode.scrolling" => "Con desplazamiento",
        "history.mode.recording" => "Grabación",
        "history.mode.text" => "Texto seleccionado",
        "history.mode.opened" => "Imagen abierta",
        "history.open_picture.tip" => "Abrir un archivo de imagen en el editor ({key})",
        "history.drop" => "Suelta para abrir en el editor",
        "history.player.pause" => "Pausar",
        "history.player.mute" => "Silenciar",
        "history.player.unmute" => "Activar sonido",
        "history.player.seek" => "Posición",
        "history.player.time" => "{pos} de {dur}",
        "history.player.open_default" => "Abrir en la aplicación predeterminada",
        "history.player.close" => "Cerrar",
        "history.player.key.space" => "Espacio",
        "history.player.failed" => "No se puede reproducir este archivo",
        "history.player.failed.body" => "Ábrelo en la aplicación predeterminada.",
        _ => return None,
    })
}
