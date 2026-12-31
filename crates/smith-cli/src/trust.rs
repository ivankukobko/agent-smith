//! `smith trust`: trusting a project's config, and the level of a workspace (`[workspaces]` in the user config).
//!
//! The two are separate decisions: "I reviewed this file" is pinned to the file's hash in `trust.toml`; "I let the
//! agent do more in this folder" is a setting of the user's.

use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use smith_config::{LayerKind, LoadOptions, LoadedConfig, TrustLevel, TrustStore};

pub(crate) fn trust(out: &mut impl Write, opts: &LoadOptions, revoke: bool) -> Result<()> {
    let Some(user_dir) = &opts.user_dir else {
        bail!("no user config directory (set HOME, APPDATA or AGENT_SMITH_CONFIG_DIR)");
    };
    let Some((root, file)) = smith_config::find_project(&opts.cwd) else {
        bail!(
            "no .agent-smith/config.toml in {} or its parents",
            opts.cwd.display()
        );
    };
    let store_path = user_dir.join(smith_config::TRUST_FILE);
    let mut store = TrustStore::load(&store_path)?;
    if revoke {
        let removed = store.revoke(&root);
        store.save(&store_path)?;
        let verb = if removed {
            "Revoked trust for"
        } else {
            "Was not trusted:"
        };
        writeln!(out, "{verb} {}", root.display())?;
        return Ok(());
    }
    // Load first: a broken config is never recorded as trusted, and we pin exactly the bytes we validated.
    let loaded = crate::setup::load_config(opts)?;
    let Some(project) = loaded.project.filter(|p| p.root == root) else {
        bail!("{} changed while loading; try again", file.display());
    };
    if project.trusted {
        writeln!(out, "{} is already trusted.", root.display())?;
        return Ok(());
    }
    store.trust(&root, &project.sha256);
    store.save(&store_path)?;
    writeln!(
        out,
        "Trusted {} (pinned to the current contents of {}).",
        root.display(),
        file.display()
    )?;
    if !loaded.ignored_project_keys.is_empty() {
        writeln!(out, "These project settings now apply:")?;
        for key in &loaded.ignored_project_keys {
            writeln!(out, "  {key}")?;
        }
    }
    writeln!(
        out,
        "Any change to that file revokes trust until you run `smith trust` again."
    )?;
    Ok(())
}

/// The folder whose `[workspaces]` entry applies to the workspace at `opts.cwd`: the workspace, or the main checkout
/// when it is one of smith's worktrees.
fn entry_root(opts: &LoadOptions) -> PathBuf {
    let from = opts.entry_from.clone().or_else(|| main_checkout(&opts.cwd));
    smith_config::find_workspace_root(from.as_deref().unwrap_or(&opts.cwd))
}

/// The folder in the main checkout that `cwd`'s workspace stands for, when that is one of smith's worktrees.
pub(crate) fn main_checkout(cwd: &Path) -> Option<PathBuf> {
    main_checkout_in(cwd, &crate::setup::state_dir()?)
}

/// [`main_checkout`], with smith's worktrees under `state`.
pub(crate) fn main_checkout_in(cwd: &Path, state: &Path) -> Option<PathBuf> {
    let root = smith_config::find_workspace_root(cwd);
    let worktree = crate::worktree::detect(&root, state)?;
    let inside = worktree.workspace.strip_prefix(&worktree.path).ok()?;
    Some(worktree.main.join(inside))
}

/// `existing` (a user config file, or "") with `level` for the workspace at `root`. An entry that says nothing else
/// goes when the level goes back to `standard`. Comments and layout are kept.
fn with_level(
    existing: &str,
    root: &Path,
    home: Option<&Path>,
    level: TrustLevel,
) -> Result<String> {
    use toml_edit::{DocumentMut, Item, Table, value};

    let mut doc: DocumentMut = existing
        .parse()
        .context("the user config isn't valid TOML")?;
    if doc.as_table().is_empty() {
        doc["version"] = value(i64::from(smith_config::CONFIG_VERSION));
    }
    if doc.get("workspaces").is_none() {
        let mut t = Table::new();
        t.set_implicit(true);
        doc["workspaces"] = Item::Table(t);
    }
    let workspaces = doc["workspaces"]
        .as_table_like_mut()
        .ok_or_else(|| anyhow!("`workspaces` in the user config isn't a table"))?;
    let key = workspaces
        .iter()
        .map(|(key, _)| key.to_owned())
        .find(|key| smith_config::workspace_key_path(key, home).as_deref() == Some(root));
    match (key, level) {
        (None, TrustLevel::Standard) => {}
        (Some(key), TrustLevel::Standard) => {
            let empty = workspaces
                .get_mut(&key)
                .and_then(Item::as_table_like_mut)
                .is_some_and(|entry| {
                    entry.remove("level");
                    entry.is_empty()
                });
            if empty {
                workspaces.remove(&key);
            }
        }
        (Some(key), level) => {
            workspaces
                .get_mut(&key)
                .and_then(Item::as_table_like_mut)
                .ok_or_else(|| anyhow!("workspaces.{key:?} isn't a table"))?
                .insert("level", value(level.as_str()));
        }
        (None, level) => {
            let mut entry = Table::new();
            entry["level"] = value(level.as_str());
            workspaces.insert(&root.display().to_string(), Item::Table(entry));
        }
    }
    if workspaces.is_empty() {
        doc.remove("workspaces");
    }
    Ok(doc.to_string())
}

/// Writes `level` for the workspace at `opts.cwd` to the user config, and returns that file and the folder.
pub(crate) fn save_level(opts: &LoadOptions, level: TrustLevel) -> Result<(PathBuf, PathBuf)> {
    let Some(path) = opts
        .user_dir
        .as_ref()
        .map(|d| d.join(smith_config::CONFIG_FILE))
    else {
        bail!("no user config directory (set HOME, APPDATA or AGENT_SMITH_CONFIG_DIR)");
    };
    let root = entry_root(opts);
    if level != TrustLevel::Standard
        && let Some(what) = smith_config::too_broad(&root, opts.home.as_deref())
    {
        bail!(
            "{} is {what}, so everything in it would get this level: run this in a project folder (one with .git or \
             .agent-smith/)",
            root.display()
        );
    }
    let existing = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e).with_context(|| format!("cannot read {}", path.display())),
    };
    let text = with_level(&existing, &root, opts.home.as_deref(), level)?;
    if text != existing {
        smith_config::validate_user_layer(&text)
            .context("the result wouldn't be a valid config")?;
        crate::models::write_config(&path, &text)?;
    }
    Ok((path, root))
}

/// `smith trust --level …`
pub(crate) fn set_level(out: &mut impl Write, opts: &LoadOptions, level: TrustLevel) -> Result<()> {
    let (path, root) = save_level(opts, level)?;
    writeln!(
        out,
        "{} is now {level} (in {}).",
        root.display(),
        path.display()
    )?;
    show(out, opts)
}

/// `smith trust --show`
pub(crate) fn show(out: &mut impl Write, opts: &LoadOptions) -> Result<()> {
    let loaded = crate::setup::load_config(opts)?;
    let config = &loaded.config;
    let root = smith_config::find_workspace_root(&opts.cwd);
    writeln!(out, "workspace:       {}", root.display())?;
    let entry = loaded
        .layers
        .iter()
        .find(|l| l.kind == LayerKind::Workspace)
        .and_then(|l| l.source.as_ref())
        .map(|key| format!(", from workspaces.\"{}\" in your config", key.display()))
        .unwrap_or_default();
    writeln!(
        out,
        "level:           {} ({}){entry}",
        config.level,
        config.level.describe()
    )?;
    let project = match &loaded.project {
        None => "none",
        Some(p) if p.trusted => "trusted",
        Some(_) => "not trusted, can only narrow permissions (`smith trust` applies all of it)",
    };
    writeln!(out, "project config:  {project}")?;
    writeln!(out, "approval mode:   {}", config.approval)?;
    writeln!(
        out,
        "command network: {}",
        if config.sandbox.network { "on" } else { "off" }
    )?;
    if !config.policy.commands.allow_outside.is_empty() {
        writeln!(out, "run outside the sandbox without asking:")?;
        for rule in &config.policy.commands.allow_outside {
            writeln!(out, "  {}", rule.join(" "))?;
        }
    }
    Ok(())
}

/// What to say when a session starts in a workspace with a level.
pub(crate) fn level_notice(level: TrustLevel) -> Option<String> {
    (level != TrustLevel::Standard).then(|| {
        format!(
            "this workspace's level is {level}: {} (`smith trust --level standard` goes back)",
            level.describe()
        )
    })
}

/// Says which settings of the project's config only the user's own can have, if it has any.
pub(crate) fn user_only_notice(loaded: &LoadedConfig) -> Option<String> {
    let project = loaded.project.as_ref()?;
    (!loaded.user_only_keys.is_empty()).then(|| {
        format!(
            "ignored in {}: {} (only your own config can set these, even for a trusted project)",
            project.file.display(),
            loaded.user_only_keys.join(", ")
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_level_is_written_and_taken_back_without_touching_the_rest() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = dunce::canonicalize(tmp.path()).expect("canonical");
        let root = home.join("my.project");
        std::fs::create_dir(&root).expect("mkdir");
        let set = |text: &str, level| with_level(text, &root, Some(&home), level).expect("edit");

        let before = "# mine\nversion = 1\n\n[limits]\nmax_turns = 9 # few\n";
        let relaxed = set(before, TrustLevel::Relaxed);
        assert!(relaxed.starts_with(before), "{relaxed}");
        let config = smith_config::validate_user_layer(&relaxed).expect("valid");
        assert_eq!(config.workspaces.len(), 1, "{relaxed}");
        assert_eq!(
            config.workspaces.values().next().expect("entry").level,
            TrustLevel::Relaxed
        );
        assert_eq!(set(&relaxed, TrustLevel::Standard), before);

        // An entry spelled another way is the same one, and what else it says stays.
        let own = "[workspaces.\"~/my.project\"]\nlevel = \"open\"\ndefault_model = \"a/b\"\n";
        assert_eq!(
            set(own, TrustLevel::Standard),
            "[workspaces.\"~/my.project\"]\ndefault_model = \"a/b\"\n"
        );
        assert!(set(own, TrustLevel::Relaxed).contains("level = \"relaxed\""));
        assert_eq!(set(before, TrustLevel::Standard), before);
    }
}
