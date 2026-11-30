//! Мови з розширень Zed (B-036, PRD §1.2b): з розширення береться лише те,
//! що доповнює движки, — граматики tree-sitter (`grammars/*.wasm`) і мови
//! (`languages/*/config.toml` з запитами `*.scm`). Теми, мовні сервери,
//! команди й код розширення (`extension.wasm`) не беруться. `extension_host`
//! Zed не використовується: він тягне клієнт і телеметрію (PRD §1.2a).
//!
//! Розширення лежать у `$XDG_DATA_HOME/zmc/extensions/<id>/` — розпакований
//! архів реєстру Zed. Пошук і завантаження — через `curl` і `tar` системи.
//! Функції пошуку, установки й видалення блокуючі: їх крутять у фоні.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context as _, Result, anyhow};
use futures::FutureExt as _;
use language::{LanguageConfig, LanguageQueries, LanguageRegistry, LoadedLanguage, QueryFileContents, QueryFiles};

/// Реєстр розширень Zed.
const REGISTRY: &str = "https://api.zed.dev";
/// Схема маніфесту, яку ми розуміємо (`extension.toml`).
const MAX_SCHEMA_VERSION: &str = "1";

/// Каталог розширень ZMC.
pub fn dir() -> PathBuf {
    let base = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".local/share"));
    base.join("zmc/extensions")
}

#[derive(serde::Deserialize)]
struct Manifest {
    id: String,
    name: String,
    version: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    languages: Vec<PathBuf>,
    #[serde(default)]
    grammars: BTreeMap<String, toml::Value>,
}

/// Установлене розширення.
#[derive(Clone, Debug)]
pub struct Installed {
    pub id: String,
    pub name: String,
    pub version: String,
    pub description: String,
    /// Каталог розширення.
    pub path: PathBuf,
    /// Каталоги мов у ньому.
    languages: Vec<PathBuf>,
    /// Граматики: назва → файл `.wasm`.
    grammars: Vec<(String, PathBuf)>,
}

impl Installed {
    fn read(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path.join("extension.toml")).context("extension.toml")?;
        let manifest: Manifest = toml::from_str(&text).context("extension.toml")?;
        // Старі маніфести (схема 0) мов не перелічують — мови в `languages/`.
        let languages = if manifest.languages.is_empty() {
            std::fs::read_dir(path.join("languages"))
                .map(|entries| entries.flatten().map(|e| e.path()).filter(|p| p.join(LanguageConfig::FILE_NAME).is_file()).collect())
                .unwrap_or_default()
        } else {
            manifest.languages.iter().map(|language| path.join(language)).collect()
        };
        let grammars = manifest
            .grammars
            .keys()
            .map(|name| (name.clone(), path.join("grammars").join(format!("{name}.wasm"))))
            .filter(|(_, wasm)| wasm.is_file())
            .collect();
        Ok(Self {
            id: manifest.id,
            name: manifest.name,
            version: manifest.version,
            description: manifest.description.unwrap_or_default(),
            path: path.to_path_buf(),
            languages,
            grammars,
        })
    }

    /// Назви мов розширення.
    pub fn language_names(&self) -> Vec<String> {
        self.languages
            .iter()
            .filter_map(|dir| std::fs::read_to_string(dir.join(LanguageConfig::FILE_NAME)).ok())
            .filter_map(|text| LanguageConfig::from_toml(&text).ok())
            .map(|config| config.name.to_string())
            .collect()
    }
}

/// Установлені розширення, за назвою.
pub fn installed() -> Vec<Installed> {
    let Ok(entries) = std::fs::read_dir(dir()) else {
        return Vec::new();
    };
    let mut list: Vec<Installed> = entries
        .flatten()
        .filter(|entry| entry.path().is_dir() && !entry.file_name().to_string_lossy().starts_with('.'))
        .filter_map(|entry| match Installed::read(&entry.path()) {
            Ok(installed) => Some(installed),
            Err(err) => {
                log::warn!("розширення {}: {err:#}", entry.path().display());
                None
            }
        })
        .collect();
    list.sort_by_key(|installed| installed.name.to_lowercase());
    list
}

/// Мови розширення — у реєстр. `taken` — назви мов, що вже є (вшиті мають
/// перевагу). Повертає зареєстровані назви й шаблони першого рядка.
pub(crate) fn register(registry: &Arc<LanguageRegistry>, extension: &Installed, taken: &[String]) -> Vec<(String, Option<regex::Regex>)> {
    registry.register_wasm_grammars(extension.grammars.iter().map(|(name, path)| (Arc::from(name.as_str()), path.clone())).collect());
    let mut registered = Vec::new();
    for language in &extension.languages {
        let config = match std::fs::read_to_string(language.join(LanguageConfig::FILE_NAME)).map_err(anyhow::Error::from).and_then(|text| {
            LanguageConfig::from_toml(&text).map_err(anyhow::Error::from)
        }) {
            Ok(config) => config,
            Err(err) => {
                log::warn!("мова {}: {err:#}", language.display());
                continue;
            }
        };
        let name = config.name.to_string();
        if taken.contains(&name) || registered.iter().any(|(n, _)| *n == name) {
            continue;
        }
        let first_line = config.matcher.first_line_pattern.clone();
        let path = language.clone();
        registry.register_language(
            config.name.clone(),
            config.grammar.clone(),
            config.matcher.clone(),
            config.hidden,
            None,
            Arc::new(move || {
                let path = path.clone();
                async move { load_language(&path) }.boxed()
            }),
        );
        registered.push((name, first_line));
    }
    registered
}

/// Мова з каталогу розширення: `config.toml` і запити.
fn load_language(path: &Path) -> Result<LoadedLanguage> {
    let config = LanguageConfig::from_toml(&std::fs::read_to_string(path.join(LanguageConfig::FILE_NAME))?)?;
    let files = QueryFiles::all()
        .query_files()
        .filter_map(|file| {
            let contents = std::fs::read_to_string(path.join(file.file_name())).ok()?;
            Some(QueryFileContents::new(file, contents.into()))
        })
        .collect::<Vec<_>>();
    Ok(LoadedLanguage {
        config,
        queries: LanguageQueries::from_files(files),
        context_provider: None,
        toolchain_provider: None,
        manifest_name: None,
    })
}

/// Розширення в реєстрі Zed.
#[derive(Clone, Debug)]
pub struct Found {
    pub id: String,
    pub name: String,
    pub version: String,
    pub description: String,
}

/// Пошук у реєстрі Zed — лише розширення з мовами. Блокує.
pub fn search(query: &str) -> Result<Vec<Found>> {
    let url = format!(
        "{REGISTRY}/extensions?max_schema_version={MAX_SCHEMA_VERSION}&provides=languages&filter={}",
        encode(query)
    );
    let body = curl(&["-fsSL", &url])?;
    let value: serde_json::Value = serde_json::from_slice(&body).context("registry answer")?;
    let text = |item: &serde_json::Value, key: &str| item.get(key).and_then(|v| v.as_str()).unwrap_or_default().to_string();
    Ok(value
        .get("data")
        .and_then(|data| data.as_array())
        .map(|items| {
            items
                .iter()
                .map(|item| Found {
                    id: text(item, "id"),
                    name: text(item, "name"),
                    version: text(item, "version"),
                    description: text(item, "description"),
                })
                .filter(|found| !found.id.is_empty())
                .collect()
        })
        .unwrap_or_default())
}

/// Установити розширення `id` з реєстру (поверх наявного). Блокує.
pub fn install(id: &str) -> Result<Installed> {
    if id.is_empty() || !id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
        return Err(anyhow!("bad extension id {id:?}"));
    }
    let root = dir();
    std::fs::create_dir_all(&root)?;
    let staging = root.join(format!(".install-{id}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&staging);
    std::fs::create_dir_all(&staging)?;
    let archive = staging.join("extension.tar.gz");
    let url = format!(
        "{REGISTRY}/extensions/{id}/download?min_schema_version=0&max_schema_version={MAX_SCHEMA_VERSION}&min_wasm_api_version=0.0.0&max_wasm_api_version=0.8.0"
    );
    let result = (|| {
        curl(&["-fsSL", "-o", &archive.to_string_lossy(), &url])?;
        let unpacked = staging.join("x");
        std::fs::create_dir_all(&unpacked)?;
        let out = std::process::Command::new("tar").arg("-xzf").arg(&archive).arg("-C").arg(&unpacked).output()?;
        if !out.status.success() {
            return Err(anyhow!("tar: {}", String::from_utf8_lossy(&out.stderr).trim()));
        }
        // Перевірка до заміни: зламаний архів не стирає робочого розширення.
        Installed::read(&unpacked)?;
        let target = root.join(id);
        let _ = std::fs::remove_dir_all(&target);
        std::fs::rename(&unpacked, &target)?;
        Installed::read(&target)
    })();
    let _ = std::fs::remove_dir_all(&staging);
    result
}

/// Видалити розширення `id`. Його мови лишаються в реєстрі до перезапуску.
pub fn remove(id: &str) -> std::io::Result<()> {
    if id.is_empty() || id.contains('/') || id.starts_with('.') {
        return Err(std::io::Error::other("bad extension id"));
    }
    std::fs::remove_dir_all(dir().join(id))
}

fn curl(args: &[&str]) -> Result<Vec<u8>> {
    let out = std::process::Command::new("curl")
        .args(args)
        .output()
        .context("curl is needed to reach the Zed extension registry")?;
    if !out.status.success() {
        return Err(anyhow!("curl: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    Ok(out.stdout)
}

/// Значення параметра URL.
fn encode(text: &str) -> String {
    text.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::disallowed_methods)]

    use super::*;

    /// Розширення з мовою й граматикою читається з каталогу.
    #[test]
    fn маніфест_і_мови() {
        let root = tempfile::tempdir().unwrap();
        let ext = root.path().join("toml");
        std::fs::create_dir_all(ext.join("languages/toml")).unwrap();
        std::fs::create_dir_all(ext.join("grammars")).unwrap();
        std::fs::write(
            ext.join("extension.toml"),
            "id = \"toml\"\nname = \"TOML\"\nversion = \"1.0.3\"\nschema_version = 1\nlanguages = [\"languages/toml\"]\n[grammars.toml]\nrepository = \"x\"\nrev = \"y\"\n",
        )
        .unwrap();
        std::fs::write(ext.join("grammars/toml.wasm"), b"\0asm").unwrap();
        std::fs::write(
            ext.join("languages/toml/config.toml"),
            "name = \"TOML\"\ngrammar = \"toml\"\npath_suffixes = [\"toml\"]\n",
        )
        .unwrap();
        let installed = Installed::read(&ext).unwrap();
        assert_eq!((installed.id.as_str(), installed.version.as_str()), ("toml", "1.0.3"));
        assert_eq!(installed.grammars.len(), 1);
        assert_eq!(installed.language_names(), vec!["TOML".to_string()]);
        assert_eq!(encode("a b/ц"), "a%20b%2F%D1%86");
    }
}
