"""Lo que la herramienta no puede deducir sola: qué propiedades enseñan texto y qué cadenas no.

Si tras una fusión la herramienta lista algo «por revisar», la respuesta se anota aquí.
"""

import re

# ------------------------------------------------------------------ .slint

# Propiedades cuyo valor se lee en pantalla (o lo lee un lector de pantalla).
VISIBLES = {
    "model",
    "text", "label", "title", "subtitle", "placeholder", "placeholder-text", "hint", "detail",
    "accessible-label", "accessible-description", "accessible-value", "button", "note", "empty",
    "tooltip", "tip", "caption", "heading", "message", "notice", "description", "qr-status",
    "sections", "keywords", "options", "names", "looks", "expiries", "durations", "inputs",
    "outputs", "noise-levels", "choices", "tabs", "labels", "for", "return",
}
# Propiedades que nunca se leen: claves, dibujos, fuentes.
OCULTAS = {
    "autonyms",
    "commands", "glyph", "icon", "icons", "font-family", "kind", "status", "me-status", "what",
    "swatches", "unit", "initials", "key", "id", "action", "shape", "page-key",
}
# En una propiedad oculta, estas palabras sí se enseñan.
EXCEPCIONES = {"what": {"servidor", "categoría", "canal"}}
# Funciones a las que se les pasa texto visible: su argumento se traduce.
FUNCIONES_VISIBLES = {"root.label.ends-with"}

# Cadenas que se escriben igual en los tres idiomas: no entran en el catálogo.
IGUALES = {
    "Google", "Google Lens", "Unindent", "Lottie", "DiscolFy", "MyMemory (api.mymemory.translated.net)", "YouTube Music", "Spotify Connect", "Ⅱ",
    "PC", "Hz", "kHz", "h", "min", "s", "Ctrl", "Alt", "K", "F", "ms", "MB", "GB", "CPU", "RAM", "DisCol", "Discord", "Spotify", "GIF", "Stickers", "Emojis", "QuickCSS", "OK", "URL", "ID",
    "Nitro", "AutoMod", "Windows", "Eclipse", "Void", "Horizon", "Ashes", "Storm", "Blade",
    "Static", "Phantom", "Aa", "Esc", "px", "dB", "Token", "Consolas", "Segoe UI",
    "Segoe MDL2 Assets", "FPS", "YouTube", "Twitch", "Protanopia", "Catppuccin", "Nord", "Gruvbox", "Tokyo Night", "Rosé Pine", "A+", "A−", "Karaoke", "https://discord.gg/hTKzmak",
}
DIBUJO = re.compile(r"^\s*[Mm]\s*(-?[\d.]|\\\{)")
CLAVE = re.compile(r"^[a-z0-9]+([-_:.][a-z0-9]+)*$")


def igual(v):
    """Todo lo que se lee es nombre propio, tecla o unidad: no hay nada que traducir."""
    if v.strip() in IGUALES:
        return True
    palabras = re.findall(r"[^\W_]+", v)
    return bool(palabras) and all(p in IGUALES or p.isdigit() for p in palabras)


class Slint:
    visibles, ocultas, excepciones = VISIBLES, OCULTAS, EXCEPCIONES
    funciones_visibles = FUNCIONES_VISIBLES

    @staticmethod
    def igual(v):
        return igual(v)

    @staticmethod
    def dibujo(v):
        return bool(DIBUJO.match(v)) or v.startswith("#")

    @staticmethod
    def parece_texto(v):
        return not (DIBUJO.match(v) or v.startswith("#") or CLAVE.match(v))


# -------------------------------------------------------------------- .rs

# Archivos sin textos para el usuario (registros, protocolo, pruebas).
ARCHIVOS_FUERA = {
    "app/src/emoji_pt.rs",  # Índice de búsqueda de emojis en portugués.
    "app/src/net_mock.rs", "app/src/voice_log.rs", "app/src/voice_live.rs", "app/src/webid.rs",
    "app/src/video_windows.rs", "app/src/animated_bg.rs", "app/src/denoise.rs",
    "core/src/identity.rs", "core/src/rest.rs", "core/src/model.rs", "core/src/store.rs",
    "core/src/presence.rs", "core/src/activity.rs", "core/src/idioma.rs",
    "core/src/idioma_tabla.rs", "core/src/relationships.rs",
    "core/src/lru.rs", "core/src/sorted_map.rs",
}
CARPETAS_FUERA = ("core/src/gateway/", "video-helper/", "voice/", "names/", "pixels/")

# Lo que se pasa a estas funciones y macros no se lee en pantalla.
FUNCIONES_OCULTAS = {
    "expect", "join", "header", "insert", "var", "var_os", "get", "name", "write_str", "wide_key",
    "starts_with", "ends_with", "strip_prefix", "strip_suffix", "contains", "split", "split_once",
    "rsplit_once", "trim_start_matches", "trim_end_matches", "find", "eq_ignore_ascii_case",
    "debug_struct", "debug_tuple", "field", "log", "line", "user_agent", "enabled", "other",
    "extension", "with_extension", "reg_string", "eprintln_once", "replace", "action", "option",
}
# Cadenas sueltas que parecen texto y no lo son, por archivo.
CADENAS_OCULTAS = {
    # Guiones de la página y canción inventada de la app falsa.
    "app/src/music/web.rs": {
        "const v=document.querySelector('video'),p=document.querySelector('#movie_player'),ad=p&&p.classList.contains('ad-showing');",
        "if(!ad&&p)p.seekTo({},true)", "if(v)v.play()", "if(v)v.pause()",
        "if(!ad){{const b=document.querySelector('ytmusic-player-bar {c}');b&&b.click()}}",
    },
    "app/src/music/mod.rs": {
        "Las luces duermen sobre el mar", "y el viento aprende a respirar",
        "Quédate un rato, cuéntame más", "que la mañana puede esperar",
        "Suena bajito, no digas adiós", "la noche es larga y cabe la voz",
        "Luces de muestra", "Artista inventado", "Quédate un rato,", "cuéntame más",
    },
    "app/src/updater/rollback.rs": {"Rescate"},
    "app/src/plugins/gallery.rs": {"fondo-{id}-{}.bucle", "galeria-{id}-{}-{}.bucle"},
    "app/src/ui/social.rs": {"apodos-{owner}.json"},
    "core/src/search.rs": {"sticker"},
    "app/src/plugins/registry.rs": {"¡Hola!"},
}
CADENAS_OCULTAS_SIEMPRE = {
    "bucle:{name}", "discol-fondo-{}-{n}.tmp", "p50 {a:.2} p95 {b:.2} p99 {c:.2} peor {worst:.2} ms",
    "{:.1} pasos/s; intervalo {}; coste {}\n",
    "discol-pegado-", "captura-{}.{ext}", "Counter-Strike 2", "Dota 2",
    "Overwatch 2", "osu!", "X-Audit-Log-Reason", "dl-video-{:08x}{:04x}{:04x}{:016x}", ":primary",
    "video.{ext}", "carpeta:", "discol-hilo:", "discol-mensaje:", "authorization:", "www.", "mfa.",
    "glpat-", "xoxb-", "xoxp-", "Battle.net", "Bungie.net",
}
# Palabras en minúscula que sí se leen en pantalla (las demás se toman por claves).
PALABRAS = {
    "app/src/ui.rs": {"archivo", "archivos", "ayer {hm}"},
    "app/src/call.rs": {"Conectado · {} ms"},
    "app/src/share.rs": {"cancelado", "detenido"},
    "app/src/ui/card.rs": {" y ", "amigo", "amigos", "servidor", "servidores"},
    "app/src/ui/guild_settings.rs": {"minuto", "minutos", "hora", "horas"},
    "app/src/ui/messages.rs": {
        "alguien", "voto", "votos", "domingo", "lunes", "martes", "jueves", "viernes", "enero",
        "febrero", "marzo", "abril", "mayo", "junio", "julio", "agosto", "septiembre", "octubre",
        "noviembre", "diciembre",
    },
    "app/src/ui/invites.rs": {
        "ene", "feb", "mar", "abr", "may", "jun", "jul", "ago", "sept", "oct", "nov", "dic",
    },
    "app/src/ui/moderation.rs": {"las {t}"},
    "app/src/ui/search.rs": {"#canal"},
    "core/src/audit_log.rs": {
        "puesto", "quitado", "cambiado", "ninguno", "no", "{label}: {a} → nada",
        "{label}: cambiados",
    },
    "core/src/automod.rs": {
        "palabra", "palabras", "expresiones", "lista", "listas", "bloquea", "avisa",
    },
    "core/src/channel_ops.rs": {"desconocido"},
    "core/src/guild_ops.rs": {"miembro", "miembros"},
    "core/src/search.rs": {
        "de", "menciona", "en", "contiene", "antes", "durante", "fijado", "enlace", "imagen",
        "archivo", "sticker", "hoy", "ayer", "no",
    },
    "core/src/text.rs": {"@usuario", "@rol", "#canal"},
}
# Tablas `const` cuyo lector ya pasa la celda por t!(…).
TABLAS = {
    "app/src/audio_prefs.rs:EQ_PRESETS", "app/src/modes.rs:NAMES",
    "app/src/extras.rs:LANGS", "app/src/plugins/registry.rs:REGISTRY", "app/src/ui/invites.rs:MONTHS",
    "app/src/ui/messages.rs:DAYS", "app/src/ui/messages.rs:MONTHS", "core/src/audit_log.rs:ACTIONS",
    "core/src/audit_log.rs:KEYS", "core/src/audit_log.rs:PERMISSIONS", "core/src/automod.rs:KINDS",
    "core/src/automod.rs:TIMEOUTS", "core/src/guild_roles.rs:TIMEOUTS",
    "core/src/guild_roles.rs:BAN_DELETE", "core/src/guild_roles.rs:GROUPS",
    "core/src/guild_settings.rs:VERIFICATION_LEVELS", "core/src/guild_settings.rs:CONTENT_FILTERS",
    "core/src/guild_settings.rs:NOTIFICATION_LEVELS", "core/src/user_card.rs:FLAGS",
}
# Tablas sin textos que traducir.
TABLAS_OCULTAS = {"app/src/compose.rs:EMOJIS", "app/src/extras.rs:GAMES", "core/src/automod.rs:PRESETS",
    "app/src/ui/visual.rs:FONTS", "app/src/links.rs:TWINS", "app/src/ui/modes_ui.rs:THEMES",
}
CONSTANTES = set()
# Macros propias que envuelven textos de una tabla.
MACROS_TABLA = {"vec", "matches", "plugin"}
# Textos que escribe otro crate y que la app traduce al enseñarlos: solo se catalogan.
SOLO_CATALOGO = {"voice/src/cue.rs", "voice/src/device.rs",
                 "music/src/api.rs", "music/src/lib.rs", "music/src/oauth.rs"}
# Frases de registros (voz.log) mezcladas con textos visibles.
REGISTROS = re.compile(
    r"^(vídeo[ :(]|WebSocket de voz|READY \(|SESSION_DESC|Discord cerró el WebSocket|fin de la sesión|"
    r"iniciando sesión \(|terminó la sesión de Go Live|llamada terminada:|10 s sin imagen|"
    r"Consulta del bloqueo|Etiqueta de integridad|Directorio de instancia|Archivo de instancia|"
    r"Instancia ya iniciada|data:|Autodetect|Mozilla|Wait-Process|-Command|--|/SILENT)"
)
RUTA = re.compile(r"^ ?/[a-z]|^ AAAAM|^\{\w*\}(\?|/|AAAAM)|https?://|[?&]\w+=|^\{\}\{\}width=|^\w+://|^\\\\|^Software\\")
ESPANOL = re.compile(r"[áéíóúñüÁÉÍÓÚÑ¿¡«»…]")


class Rust:
    funciones_ocultas = FUNCIONES_OCULTAS
    tablas, tablas_ocultas, constantes = TABLAS, TABLAS_OCULTAS, CONSTANTES
    macros_tabla = MACROS_TABLA
    igual = staticmethod(igual)

    @staticmethod
    def ocultos(archivo):
        return CADENAS_OCULTAS.get(archivo, set()) | CADENAS_OCULTAS_SIEMPRE

    @staticmethod
    def palabras(archivo):
        return PALABRAS.get(archivo, ())

    @staticmethod
    def rust_visible(v, archivo):
        """'si', 'no' (clave, ruta) o 'duda'."""
        # Diccionarios de autocompletado por idioma.
        if archivo == "app/src/spell.rs" and v.startswith(("actually afternoon ", "agora amanhã ", "ahora alguien ")):
            return "no"
        if RUTA.search(v) or REGISTROS.match(v):
            return "no"
        # «{} y {}», «{} de {}»: solo una palabra corta entre huecos.
        if ESPANOL.search(v) or re.search(r"\s(y|o|de)\s", v) or re.search(r"[a-z]{3,}\S* +\S*[A-Za-z]|[A-Za-z]\S* +\S*[a-z]{3,}", v) or re.match(
            r"^[\s·]*\d* ?[\s·(]+[a-z]{3,}\)?$", v
        ):
            return "si"
        if re.match(r"^\W*[A-ZÁÉÍÓÚ][a-záéíóú]+[.:]?\W*$", v):
            return "si"
        if CLAVE.match(v) or v.startswith(("-", ".", "$", "[", "http")) or re.search(r"[a-z][A-Z]|\.exe$", v) or not re.search(r"[a-z]{3,}", v) or re.search(r"[/\\=<>_&?#{}]", v):
            return "no"
        return "duda"
