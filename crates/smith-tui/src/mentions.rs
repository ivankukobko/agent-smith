//! Attaching `@mentioned` workspace files, folders, and images to prompts.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use smith_core::Session;
use smith_providers::{ContentBlock, MAX_IMAGE_BYTES};
use smith_tools::Workspace;

use crate::complete;

/// Files listed for `@` completion at most.
const MAX_LISTED_FILES: usize = 50_000;
/// Largest file attached by an `@mention`, and most attached in one prompt, in bytes.
const MAX_ATTACHED_FILE: usize = 100 * 1024;
const MAX_ATTACHED_TOTAL: usize = 400 * 1024;

/// The files `@mentioned` in `mentions_source`, attached to `base_prompt`: text files appended to the prompt
/// (so the model needn't read them), images (`.png`, `.jpg`, `.gif`, `.webp`) as image blocks. Scanning
/// `mentions_source` (what the user typed) rather than an expanded custom command template ensures untrusted
/// `.agent-smith/commands/*.md` files cannot exfiltrate local files or images.
pub(crate) fn attach_mentions(
    session: &Session,
    base_prompt: &str,
    mentions_source: &str,
) -> (String, Vec<String>, Vec<ContentBlock>) {
    let workspace = session.workspace();
    let mut text = base_prompt.to_owned();
    let mut attached = Vec::new();
    let mut images = Vec::new();
    let mut total = 0usize;
    for path in complete::mentions(mentions_source) {
        if session.server_resource(&path).is_some() {
            continue; // See `attach_resources`.
        }
        if is_folder(workspace, &path) {
            attached.push(attach_folder(workspace, &path, &mut text));
            continue;
        }
        if complete::is_image_path(&path) {
            match read_image(workspace, &path) {
                Ok(Some((image, size))) => {
                    images.push(image);
                    attached.push(format!("{path} (image, {} KB)", size.div_ceil(1000)));
                }
                Ok(None) => {}
                Err(why) => attached.push(format!("{path} (not attached: {why})")),
            }
            continue;
        }
        let Ok(rel) = workspace.relative(&path) else {
            continue;
        };
        if workspace.check_read(&rel).is_err() {
            continue;
        }
        let Ok(content) = workspace.read_current(&rel) else {
            continue;
        };
        if content.len() > MAX_ATTACHED_FILE || total + content.len() > MAX_ATTACHED_TOTAL {
            text.push_str(&format!(
                "\n\n<file path=\"{path}\">(not attached: too large; read it with read_file)</file>"
            ));
            attached.push(format!("{path} (too large; only named)"));
            continue;
        }
        total += content.len();
        workspace.note_seen(&rel, &content);
        text.push_str(&format!("\n\n<file path=\"{path}\">\n{content}"));
        if !content.ends_with('\n') {
            text.push('\n');
        }
        text.push_str("</file>");
        attached.push(format!("{path} ({} lines)", content.lines().count()));
    }
    (text, attached, images)
}

/// Attaches the servers' resources `@server:uri` in `mentions_source` (what the user typed) to the prompt `text`, as
/// [`attach_mentions`] does files. `attached` gets a note about each for the transcript.
pub(crate) async fn attach_resources(
    session: &Session,
    mentions_source: &str,
    cancel: &smith_core::CancellationToken,
    text: &mut String,
    attached: &mut Vec<String>,
    images: &mut Vec<ContentBlock>,
) {
    for mention in complete::mentions(mentions_source) {
        let Some((server, uri)) = session.server_resource(&mention) else {
            continue;
        };
        let read = session.read_server_resource(server.as_ref(), uri, cancel);
        match read.await {
            Ok((content, mut found)) => {
                text.push_str(&format!(
                    "\n\n<resource server=\"{}\" uri=\"{uri}\">\n{content}\n</resource>",
                    server.name()
                ));
                attached.push(format!("{mention} ({} lines)", content.lines().count()));
                images.append(&mut found);
            }
            Err(why) => attached.push(format!("{mention} (not attached: {why})")),
        }
    }
}

/// Whether a mention names a folder: a trailing `/`, or a real directory (a symlink to one is not followed).
fn is_folder(workspace: &Workspace, path: &str) -> bool {
    path.ends_with('/')
        || workspace.relative(path).is_ok_and(|rel| {
            std::fs::symlink_metadata(workspace.absolute(&rel)).is_ok_and(|m| m.is_dir())
        })
}

/// Lists a folder the user `@mentioned` into the prompt: the names of the files in it, not their contents, so the
/// model reads only what it needs (with `read_file`). Folders outside the workspace and anything the read rules
/// deny are left out. Returns the note shown in the transcript.
fn attach_folder(workspace: &Workspace, path: &str, text: &mut String) -> String {
    const MAX_NAMES: usize = 200;
    let outside = format!("{path} (not attached: folders must be inside the workspace)");
    let folder = path.trim_end_matches('/');
    let folder = if folder.is_empty() { "." } else { folder };
    let Ok(rel) = workspace.relative(folder) else {
        return outside;
    };
    // Resolve links, so a folder that is a link out of the workspace is not listed.
    let Ok(canonical) = canonicalize_clean(&workspace.absolute(&rel)) else {
        return format!("{path} (not attached: no such folder)");
    };
    if !canonical.starts_with(workspace.root()) {
        return outside;
    }
    if workspace.guard().is_read_denied(&canonical) {
        return format!("{path} (not attached: the read rules deny it)");
    }
    let names: Vec<String> = workspace
        .walk_files(&canonical)
        .into_iter()
        .filter(|rel| !workspace.guard().is_read_denied(&workspace.absolute(rel)))
        .map(|rel| Workspace::display(&rel))
        .collect();
    text.push_str(&format!("\n\n<folder path=\"{path}\">\n"));
    if names.is_empty() {
        text.push_str("(no files)\n");
    }
    text.push_str("(the files in it, by name; read the ones you need with read_file)\n");
    for name in names.iter().take(MAX_NAMES) {
        text.push_str(name);
        text.push('\n');
    }
    if names.len() > MAX_NAMES {
        text.push_str(&format!("… and {} more\n", names.len() - MAX_NAMES));
    }
    text.push_str("</folder>");
    format!("{path} ({} files, names only)", names.len())
}

/// What the `@` popup completes: every workspace file that isn't read-denied, and each folder above them (with a
/// trailing `/`). Names with spaces are left out, since a mention can't name them.
pub(crate) fn listed_paths(workspace: &Workspace) -> Vec<String> {
    let files: Vec<PathBuf> = workspace
        .walk_files(workspace.root())
        .into_iter()
        .filter(|rel| !workspace.guard().is_read_denied(&workspace.absolute(rel)))
        .collect();
    let mut folders = BTreeSet::new();
    for rel in &files {
        for dir in rel.ancestors().skip(1) {
            if !dir.as_os_str().is_empty() {
                folders.insert(format!("{}/", Workspace::display(dir)));
            }
        }
    }
    folders
        .into_iter()
        .chain(files.iter().map(|rel| Workspace::display(rel)))
        .filter(|path| !path.contains(char::is_whitespace))
        .take(MAX_LISTED_FILES)
        .collect()
}

/// An image the user named: in the workspace (confined and read-deny checked after symlink resolution) or
/// outside by an explicit absolute or `~/` path (still read-deny checked after canonicalization).
/// `Ok(None)`: there's no such file (the mention wasn't meant as one).
fn read_image(workspace: &Workspace, path: &str) -> Result<Option<(ContentBlock, usize)>, String> {
    let (file, confine_to_workspace) = match workspace.relative(path) {
        Ok(rel) => {
            if workspace.check_read(&rel).is_err() {
                return Err("the read rules deny it".into());
            }
            (workspace.absolute(&rel), true)
        }
        Err(_) => {
            let expanded = if let Some(rest) = path.strip_prefix("~/") {
                match std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) {
                    Some(home) => PathBuf::from(home).join(rest),
                    None => return Ok(None),
                }
            } else {
                PathBuf::from(path)
            };
            (expanded, false)
        }
    };
    if !file.is_absolute() {
        return Ok(None);
    }
    let Ok(canonical) = canonicalize_clean(&file) else {
        return Ok(None);
    };
    if confine_to_workspace && !canonical.starts_with(workspace.root()) {
        return Err("the path leaves the workspace".into());
    }
    if workspace.guard().is_read_denied(&canonical) {
        return Err("the read rules deny it".into());
    }
    let meta = std::fs::metadata(&canonical).map_err(|e| e.to_string())?;
    if !meta.is_file() {
        return Ok(None);
    }
    let size = meta.len();
    if size > MAX_IMAGE_BYTES as u64 {
        return Err(format!(
            "{} KB is too large (at most {} KB)",
            size.div_ceil(1000),
            MAX_IMAGE_BYTES / 1000
        ));
    }
    let bytes = std::fs::read(&canonical).map_err(|e| e.to_string())?;
    let image = ContentBlock::image(&bytes)?;
    Ok(Some((image, bytes.len())))
}

fn canonicalize_clean(path: &Path) -> std::io::Result<PathBuf> {
    let p = std::fs::canonicalize(path)?;
    if cfg!(windows)
        && let Some(stripped) = p.to_str().and_then(|s| s.strip_prefix(r"\\?\"))
    {
        return Ok(PathBuf::from(stripped));
    }
    Ok(p)
}

#[cfg(test)]
mod tests {
    use super::listed_paths;

    #[test]
    fn the_mention_popup_offers_folders_with_a_trailing_slash() {
        let tmp = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir_all(tmp.path().join("src/deep")).expect("dirs");
        std::fs::create_dir_all(tmp.path().join("docs")).expect("dirs");
        std::fs::write(tmp.path().join("src/deep/b.rs"), "x").expect("write");
        std::fs::write(tmp.path().join("docs/guide.md"), "x").expect("write");
        std::fs::write(tmp.path().join("my notes.txt"), "x").expect("write");
        let cfg = smith_config::Config {
            approval: smith_config::ApprovalMode::Ask,
            ..smith_config::Config::default()
        };
        let policy = smith_policy::Policy::new(&cfg, None)
            .expect("policy")
            .with_sandbox(true);
        let ws = smith_tools::Workspace::open(tmp.path(), policy.paths().clone()).expect("ws");
        let listed = listed_paths(&ws);
        for want in [
            "src/",
            "src/deep/",
            "src/deep/b.rs",
            "docs/",
            "docs/guide.md",
        ] {
            assert!(listed.iter().any(|p| p == want), "{want} in {listed:?}");
        }
        assert!(
            !listed.iter().any(|p| p.contains("notes")),
            "names with spaces can't be mentioned: {listed:?}"
        );
    }
}
