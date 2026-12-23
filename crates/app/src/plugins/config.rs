use super::{
    registry::{self, Kind, Native},
    themes,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};

pub type Result<T> = std::result::Result<T, &'static str>;
pub const LIMIT: usize = 512 * 1024;

#[derive(Clone, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields, default)]
pub struct Entry {
    pub enabled: bool,
    pub options: BTreeMap<String, Value>,
}

// El intérprete solo conoce dos instrucciones. Ninguna recibe identificadores,
// rutas, objetos de red, credenciales ni referencias a la ventana.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub name: String,
    pub version: String,
    pub author: String,
    pub permissions: Vec<String>,
    pub hooks: Vec<Hook>,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "kind", deny_unknown_fields)]
pub enum Hook {
    #[serde(rename = "command")]
    Command { command: String, response: String },
    #[serde(rename = "row")]
    Row { contains: String, label: String },
}

pub(super) fn identifier(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 40
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
}

impl Manifest {
    pub fn check(&self) -> Result<()> {
        let short =
            |s: &str| !s.trim().is_empty() && s.len() <= 128 && !s.chars().any(char::is_control);
        if !identifier(&self.name)
            || registry::find(&self.name).is_some()
            || !short(&self.author)
            || !short(&self.version)
            || self.hooks.len() != 1
            || self.permissions.len() != 1
        {
            return Err(t!("Manifiesto inválido. Se admite un gancho y su permiso."));
        }
        let valid = match &self.hooks[0] {
            Hook::Command { command, response } => {
                self.permissions[0] == "command"
                    && command.strip_prefix('/').is_some_and(identifier)
                    && short(response)
                    && !response.contains(['@', '<'])
            }
            Hook::Row { contains, label } => {
                self.permissions[0] == "row" && short(contains) && short(label) && label.len() <= 32
            }
        };
        if valid {
            Ok(())
        } else {
            Err(t!(
                "Permiso o gancho no permitido. No hay acceso a red ni a archivos."
            ))
        }
    }
    pub fn description(&self) -> String {
        let action = match &self.hooks[0] {
            Hook::Command { command, response } => {
                tf!("Al enviar {} se envía «{}».", command, response)
            }
            Hook::Row { contains, label } => {
                tf!("Etiqueta «{}» si el texto contiene «{}».", label, contains)
            }
        };
        format!(
            "{} · v{} · {} · {action}",
            self.author, self.version, self.permissions[0]
        )
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub discol: u8,
    #[serde(default)]
    pub plugins: BTreeMap<String, Entry>,
    #[serde(default)]
    pub installed: Vec<Manifest>,
    #[serde(default)]
    pub css: String,
    #[serde(default)]
    pub appearance: super::appearance::Appearance,
    // Tema activo de la tienda y colores a restaurar al quitarlo.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store_theme: Option<(String, String, String)>,
    #[serde(default)]
    pub links: Vec<String>,
    #[serde(default)]
    pub no_trim: bool,
    #[serde(default)]
    pub no_min: bool,
    /// Sin avisos de versiones nuevas.
    #[serde(default)]
    pub no_updates: bool,
    /// Con la barra de título de Windows en vez de la de DisCol.
    #[serde(default)]
    pub system_bar: bool,
    /// De versiones anteriores (al revés y apagado): se lee y se ignora.
    #[serde(default, skip_serializing)]
    #[allow(dead_code, reason = "sin él, un archivo antiguo no se leería")]
    pub frameless: bool,
}
impl Default for Config {
    fn default() -> Self {
        Self {
            discol: 1,
            plugins: BTreeMap::new(),
            installed: vec![],
            css: String::new(),
            appearance: Default::default(),
            store_theme: None,
            links: vec![],
            no_trim: false,
            no_min: false,
            no_updates: false,
            system_bar: false,
            frameless: false,
        }
    }
}
impl Config {
    pub fn load() -> Result<Self> {
        let file = path()?;
        if !file
            .try_exists()
            .map_err(|_| t!("No se pudo abrir la configuración."))?
        {
            return Ok(Self::default());
        }
        Self::decode(&read(&file, LIMIT)?)
    }

    // El catálogo, las opciones inactivas y los enlaces solo se necesitan en Ajustes.
    pub fn runtime(mut self) -> Self {
        self.plugins.retain(|_, entry| entry.enabled);
        self.installed
            .retain(|m| self.plugins.contains_key(&m.name));
        self.installed.shrink_to_fit();
        self.links = Vec::new();
        self.store_theme = None;
        self.appearance.other_store = None;
        if self.plugins.is_empty() {
            self.plugins = BTreeMap::new();
        }
        self
    }

    pub fn enabled(&self, name: &str) -> bool {
        self.plugins.get(name).is_some_and(|e| e.enabled)
    }
    pub fn option(&self, p: &Native, key: &str) -> Value {
        self.plugins
            .get(p.name)
            .and_then(|e| e.options.get(key))
            .cloned()
            .unwrap_or_else(|| p.options.iter().find(|o| o.0 == key).unwrap().default())
    }
    pub fn flag(&self, p: &Native, key: &str) -> bool {
        self.option(p, key) == true
    }
    pub fn text<'a>(&'a self, p: &Native, key: &str) -> &'a str {
        if let Some(value) = self
            .plugins
            .get(p.name)
            .and_then(|e| e.options.get(key))
            .and_then(Value::as_str)
        {
            return value;
        }
        match p.options.iter().find(|o| o.0 == key).unwrap().2 {
            Kind::Text(s) => s,
            Kind::Choice(choices) => choices[0].0,
            _ => "",
        }
    }
    pub fn install(&mut self, m: Manifest) -> Result<()> {
        m.check()?;
        if self.installed.len() >= 16
            || self
                .installed
                .iter()
                .any(|x| x.name.eq_ignore_ascii_case(&m.name))
        {
            return Err(t!("Ya instalado o límite de 16 plugins alcanzado."));
        }
        self.installed.push(m);
        Ok(())
    }
    fn validate(&mut self) -> Result<()> {
        if self.discol != 1
            || self.links.len() > 16
            || self
                .links
                .iter()
                .any(|s| s.len() > 1024 || !s.starts_with("https://"))
        {
            return Err(t!("Copia de DisCol no compatible."));
        }
        for m in std::mem::take(&mut self.installed) {
            self.install(m)?;
        }
        for (name, e) in &self.plugins {
            if let Some(p) = registry::find(name) {
                for (key, value) in &e.options {
                    if !p.options.iter().any(|o| o.0 == key && o.validate(value)) {
                        return Err(t!("Opción de plugin no válida."));
                    }
                }
            } else if !e.options.is_empty() || !self.installed.iter().any(|m| m.name == *name) {
                return Err(t!("Plugin desconocido en la copia."));
            }
        }
        self.plugins
            .retain(|_, e| e.enabled || !e.options.is_empty());
        for (id, version, previous) in [&mut self.store_theme, &mut self.appearance.other_store]
            .into_iter()
            .flatten()
        {
            if !identifier(id) || version.len() > 32 {
                return Err(t!("Tema de tienda inválido."));
            }
            *previous = themes::normalize(previous)?;
        }
        self.css = themes::normalize(&self.css)?;
        self.appearance.validate()?;
        self.resolve_mode();
        Ok(())
    }
    pub fn decode(s: &str) -> Result<Self> {
        let mut cfg: Self = serde_json::from_str(s).map_err(|_| t!("JSON de DisCol inválido."))?;
        cfg.validate()?;
        Ok(cfg)
    }
    pub fn import(&mut self, s: &str) -> Result<String> {
        let root: Value =
            serde_json::from_str(s).map_err(|_| t!("El archivo no contiene JSON válido."))?;
        if root.get("discol").is_some() {
            *self = Self::decode(s)?;
            for m in &self.installed {
                self.plugins.remove(&m.name);
            }
            return Ok(t!(
                "Copia restaurada. Revisa y activa los plugins de terceros manualmente."
            )
            .into());
        }
        let settings = root.get("settings").unwrap_or(&root);
        let plugins = settings
            .get("plugins")
            .and_then(Value::as_object)
            .ok_or(t!("Falta settings.plugins."))?;
        let mut unsupported = vec![];
        let mut count = 0;
        let mut ignored = 0;
        for (name, values) in plugins {
            let Some(p) = registry::find(name) else {
                unsupported.push(
                    name.chars()
                        .filter(|c| !c.is_control())
                        .take(64)
                        .collect::<String>(),
                );
                continue;
            };
            let Some(enabled) = values.get("enabled").and_then(Value::as_bool) else {
                continue;
            };
            let mut e = Entry {
                enabled,
                ..Default::default()
            };
            for (key, v) in values.as_object().unwrap() {
                if key == "enabled" {
                    continue;
                }
                if name == "TextReplace"
                    && key == "stringRules"
                    && let Some(rules) = v.as_array()
                {
                    let mut taken = false;
                    for rule in rules {
                        if !rule["find"].as_str().is_some_and(|s| !s.is_empty()) {
                            continue;
                        }
                        if taken {
                            ignored += 1;
                            continue;
                        }
                        if !p.options.iter().take(2).all(|o| o.validate(&rule[o.0])) {
                            ignored += 1;
                            continue;
                        }
                        for o in p.options {
                            if o.validate(&rule[o.0]) {
                                e.options.insert(o.0.into(), rule[o.0].clone());
                            }
                        }
                        taken = true;
                    }
                    continue;
                }
                if p.options.iter().any(|o| o.0 == key && o.validate(v)) {
                    e.options.insert(key.clone(), v.clone());
                } else {
                    ignored += 1;
                }
            }
            self.plugins.insert(name.clone(), e);
            count += 1;
        }
        let field = |k: &str| root.get(k).or_else(|| settings.get(k));
        if let Some(css) = field("quickCss").and_then(Value::as_str) {
            match themes::normalize(css) {
                Ok(s) => self.css = s,
                Err(_) => ignored += 1,
            }
        }
        let mut files = vec![];
        self.links.clear();
        for key in ["enabledThemes", "themeLinks"] {
            for item in field(key)
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
            {
                if item.starts_with("https://") && item.len() <= 1024 && self.links.len() < 16 {
                    self.links.push(item.into())
                } else {
                    files.push(item.chars().take(96).collect::<String>());
                }
            }
        }
        self.validate()?;
        let mut msg = tf!(
            "{} plugins reconocidos. Opciones o CSS omitidos: {}. Enlaces en Temas: {}.",
            count,
            ignored,
            self.links.len()
        );
        if !files.is_empty() {
            msg.push_str(&tf!(" Importa manualmente: {}.", files.join(", ")));
        }
        if !unsupported.is_empty() {
            msg.push_str(&tf!(" Sin equivalente: {}.", unsupported.join(", ")));
        }
        Ok(msg.chars().take(16000).collect())
    }
    pub fn save(&mut self) -> Result<()> {
        self.validate()?;
        let path = path()?;
        std::fs::create_dir_all(path.parent().unwrap())
            .map_err(|_| t!("No se pudo crear la carpeta."))?;
        let temp = path.with_extension("json.tmp");
        self.export(&temp)?;
        std::fs::rename(temp, path).map_err(|_| t!("No se pudieron guardar los ajustes."))
    }
    pub fn export(&self, path: &Path) -> Result<()> {
        let bytes = serde_json::to_vec_pretty(self).map_err(|_| t!("No se pudo crear el JSON."))?;
        if bytes.len() > LIMIT {
            return Err(t!("Copia demasiado grande."));
        }
        std::fs::write(path, bytes).map_err(|_| t!("No se pudo escribir el archivo."))
    }
}
pub fn path() -> Result<PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA").ok_or(t!("No se encontró LOCALAPPDATA."))?;
    Ok(PathBuf::from(base).join("DiscordLigero/plugins.json"))
}
pub fn read(path: &Path, limit: usize) -> Result<String> {
    let mut s = String::new();
    std::fs::File::open(path)
        .and_then(|f| f.take(limit as u64 + 1).read_to_string(&mut s))
        .map_err(|_| t!("No se pudo leer el archivo UTF-8."))?;
    if s.len() > limit {
        return Err(t!("El archivo supera el límite de tamaño."));
    }
    Ok(s.trim_start_matches('\u{feff}').into())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn import_vencord() {
        let mut cfg = Config::default();
        let msg=cfg.import(r##"{"settings":{"plugins":{"SilentTyping":{"enabled":true,"showTypingIn":"12"},"FakeNitro":{"enabled":true,"emojiSize":96},"Other":{"enabled":true}},"themeLinks":["https://a.com/x"]},"enabledThemes":["t.css"],"quickCss":"--text-normal:#123"}"##).unwrap();
        assert!(msg.contains("Other") && msg.contains("t.css"));
        assert_eq!(cfg.links.len(), 1);
        assert_eq!(
            cfg.text(registry::find("SilentTyping").unwrap(), "showTypingIn"),
            "12"
        );
        assert_eq!(
            cfg.option(registry::find("FakeNitro").unwrap(), "emojiSize"),
            96
        );
        let copy = Config::decode(&serde_json::to_string(&cfg).unwrap()).unwrap();
        assert!(copy.enabled("SilentTyping"));
        assert!(
            Config::decode(r#"{"discol":1,"plugins":{"FakeNitro":{"options":{"emojiSize":-1}}}}"#)
                .is_err()
        );
    }
    #[test]
    fn imports_first_literal_rule() {
        let mut cfg = Config::default();
        let msg=cfg.import(r#"{"plugins":{"TextReplace":{"enabled":true,"stringRules":[{"find":"abc","replace":"xyz"},{"find":"12","replace":"34"}]}}}"#).unwrap();
        let plugin = registry::find("TextReplace").unwrap();
        assert_eq!(cfg.text(plugin, "find"), "abc");
        assert_eq!(cfg.text(plugin, "replace"), "xyz");
        assert!(msg.contains("omitidos: 1"));
    }

    #[test]
    fn sandbox() {
        let mut cfg = Config::default();
        let mut m: Manifest = serde_json::from_str(include_str!(
            "../../../../plugins-ejemplo/saludo/manifest.json"
        ))
        .unwrap();
        cfg.install(m.clone()).unwrap();
        assert!(cfg.install(m.clone()).is_err());
        m.permissions[0] = "network".into();
        assert!(m.check().is_err());
        assert!(serde_json::from_str::<Manifest>(r#"{"name":"x","version":"1","author":"y","permissions":[],"hooks":[],"script":"x"}"#).is_err());
    }
}
