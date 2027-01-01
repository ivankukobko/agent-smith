//! Updating and writing `default_model` in the user's `config.toml`.

use std::path::Path;

use anyhow::{Context, Result, anyhow};

use super::{Found, LMSTUDIO_URL, NewProvider};

/// `existing` (a user config file, or "") with `found` as the default model: its provider is added if needed, and
/// the context window the server reported is recorded unless one is set. Comments and layout are kept.
pub(crate) fn with_default_model(existing: &str, found: &Found) -> Result<String> {
    use toml_edit::{Item, Table, value};

    let mut doc = open(existing)?;
    doc["default_model"] = value(found.id.as_str());
    let (provider, model) = found
        .id
        .split_once('/')
        .ok_or_else(|| anyhow!("{} isn't <provider>/<model>", found.id))?;

    let providers = providers(&mut doc)?;
    if let Some(new) = found.new_provider
        && !providers.contains_key(provider)
    {
        let mut t = Table::new();
        match new {
            NewProvider::LmStudio => {
                t["kind"] = value("openai-compatible");
                t["base_url"] = value(LMSTUDIO_URL);
            }
            NewProvider::Hosted(hosted, _) => {
                t["kind"] = value(hosted.kind_str());
            }
        }
        if let Some(key) = new.api_key() {
            t["api_key"] = value(key);
        }
        providers.insert(provider, Item::Table(t));
    }
    if let Some(window) = found.context_window.and_then(|n| i64::try_from(n).ok()) {
        let entry = providers
            .entry(provider)
            .or_insert_with(|| Item::Table(Table::new()))
            .as_table_mut()
            .ok_or_else(|| anyhow!("providers.{provider} isn't a table"))?;
        let models = entry.entry("models").or_insert_with(|| {
            let mut t = Table::new();
            t.set_implicit(true);
            Item::Table(t)
        });
        let models = models
            .as_table_mut()
            .ok_or_else(|| anyhow!("providers.{provider}.models isn't a table"))?;
        let info = models
            .entry(model)
            .or_insert_with(|| Item::Table(Table::new()))
            .as_table_mut()
            .ok_or_else(|| anyhow!("providers.{provider}.models.{model:?} isn't a table"))?;
        if !info.contains_key("context_window") {
            info["context_window"] = value(window);
        }
    }
    Ok(doc.to_string())
}

/// The user config `existing`, or the start of a new one.
fn open(existing: &str) -> Result<toml_edit::DocumentMut> {
    let mut doc: toml_edit::DocumentMut = existing
        .parse()
        .context("the user config isn't valid TOML")?;
    if doc.as_table().is_empty() {
        doc.decor_mut().set_prefix(
            "# agent-smith user config. `smith config show` prints the effective config.\n",
        );
        doc["version"] = toml_edit::value(i64::from(smith_config::CONFIG_VERSION));
    }
    Ok(doc)
}

fn providers(doc: &mut toml_edit::DocumentMut) -> Result<&mut toml_edit::Table> {
    if doc.get("providers").is_none() {
        let mut t = toml_edit::Table::new();
        t.set_implicit(true);
        doc["providers"] = toml_edit::Item::Table(t);
    }
    doc["providers"]
        .as_table_mut()
        .ok_or_else(|| anyhow!("`providers` in the user config isn't a table"))
}

/// `existing` (a user config file, or "") with the provider `name` added. Comments and layout are kept.
pub(crate) fn with_provider(
    existing: &str,
    name: &str,
    provider: &smith_config::ProviderConfig,
) -> Result<String> {
    let mut doc = open(existing)?;
    let providers = providers(&mut doc)?;
    if providers.contains_key(name) {
        return Err(anyhow!("the config has a provider called {name} already"));
    }
    let text = provider_text(name, provider)?;
    let mut new: toml_edit::DocumentMut = text.parse().context("writing the provider")?;
    let added = new["providers"]
        .as_table_mut()
        .and_then(|t| t.remove(name))
        .ok_or_else(|| anyhow!("writing the provider"))?;
    providers.insert(name, added);
    Ok(doc.to_string())
}

/// A copy of `table` without the places its parts had in the file it was read from, so that it can go in another.
fn unplaced(table: &toml_edit::Table) -> toml_edit::Table {
    let mut copy = toml_edit::Table::new();
    copy.set_implicit(table.is_implicit());
    for (key, item) in table {
        let item = match item {
            toml_edit::Item::Table(inner) => toml_edit::Item::Table(unplaced(inner)),
            other => other.clone(),
        };
        copy.insert(key, item);
    }
    copy
}

/// The provider as it is written in a config file.
pub(crate) fn provider_text(name: &str, provider: &smith_config::ProviderConfig) -> Result<String> {
    use toml_edit::{Item, Table};
    let written = toml::to_string(provider).context("writing the provider")?;
    let mut table = written
        .parse::<toml_edit::DocumentMut>()
        .context("writing the provider")?
        .into_table();
    // Without it, models that have no settings of their own wouldn't be written at all.
    if let Some(models) = table.get_mut("models").and_then(Item::as_table_mut) {
        models.set_implicit(true);
    }
    let mut doc = toml_edit::DocumentMut::new();
    let mut all = Table::new();
    all.set_implicit(true);
    all.insert(name, Item::Table(unplaced(&table)));
    doc.insert("providers", Item::Table(all));
    Ok(doc.to_string())
}

/// Writes `text` to `path` atomically with a private unique temp file (`0600` on Unix).
pub(crate) fn write_config(path: &Path, text: &str) -> Result<()> {
    use std::io::Write;
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("cannot create {}", dir.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
        }
    }
    let tmp = path.with_extension(format!(
        "toml.{}.{}.tmp",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let write_res = (|| -> std::io::Result<()> {
        let mut file = opts.open(&tmp)?;
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&tmp, path)
    })();
    if let Err(e) = write_res {
        let _ = std::fs::remove_file(&tmp);
        return Err(e).with_context(|| format!("cannot replace {}", path.display()));
    }
    Ok(())
}

/// Makes `found` the default model in the user config at `path`, checking the result before writing it.
pub(crate) fn save_default(path: &Path, found: &Found) -> Result<()> {
    let existing = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e).with_context(|| format!("cannot read {}", path.display())),
    };
    let text = with_default_model(&existing, found)?;
    smith_config::validate_user_layer(&text).context("the result wouldn't be a valid config")?;
    write_config(path, &text)
}
