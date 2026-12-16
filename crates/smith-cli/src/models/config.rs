//! Updating and writing `default_model` in the user's `config.toml`.

use std::path::Path;

use anyhow::{Context, Result, anyhow};

use super::{Found, LMSTUDIO_URL, NewProvider};

/// `existing` (a user config file, or "") with `found` as the default model: its provider is added if needed, and
/// the context window the server reported is recorded unless one is set. Comments and layout are kept.
pub(crate) fn with_default_model(existing: &str, found: &Found) -> Result<String> {
    use toml_edit::{DocumentMut, Item, Table, value};

    let mut doc: DocumentMut = existing
        .parse()
        .context("the user config isn't valid TOML")?;
    let fresh = doc.as_table().is_empty();
    if fresh {
        doc.decor_mut().set_prefix(
            "# agent-smith user config. `smith config show` prints the effective config.\n",
        );
        doc["version"] = value(i64::from(smith_config::CONFIG_VERSION));
    }
    doc["default_model"] = value(found.id.as_str());
    let (provider, model) = found
        .id
        .split_once('/')
        .ok_or_else(|| anyhow!("{} isn't <provider>/<model>", found.id))?;

    if doc.get("providers").is_none() {
        let mut t = Table::new();
        t.set_implicit(true);
        doc["providers"] = Item::Table(t);
    }
    let providers = doc["providers"]
        .as_table_mut()
        .ok_or_else(|| anyhow!("`providers` in the user config isn't a table"))?;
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
