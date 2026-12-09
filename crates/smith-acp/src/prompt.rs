//! ACP prompt content → the text the model sees.

use agent_client_protocol::v1::schema as acp;

/// Flattens a prompt. Text stays as typed; an @-mention becomes `@path` inline. When the client embedded the
/// file's contents, they're appended after the message in a `<context>` block, so the model doesn't have to
/// read it again. Images, audio and binary resources aren't supported yet and are replaced by a note.
pub fn prompt_text(blocks: &[acp::ContentBlock]) -> String {
    let mut text = String::new();
    let mut context = String::new();
    for block in blocks {
        match block {
            acp::ContentBlock::Text(t) => text.push_str(&t.text),
            acp::ContentBlock::ResourceLink(link) => {
                text.push('@');
                text.push_str(&uri_label(&link.uri));
            }
            acp::ContentBlock::Resource(embedded) => match &embedded.resource {
                acp::EmbeddedResourceResource::TextResourceContents(r) => {
                    let label = uri_label(&r.uri);
                    text.push('@');
                    text.push_str(&label);
                    context.push_str(&format!(
                        "\n\n<context source=\"{label}\">\n{}\n</context>",
                        r.text.trim_end()
                    ));
                }
                acp::EmbeddedResourceResource::BlobResourceContents(r) => {
                    text.push_str(&format!(
                        "@{} [binary attachment omitted: not supported]",
                        uri_label(&r.uri)
                    ));
                }
                _ => text.push_str("[attachment omitted: not supported]"),
            },
            acp::ContentBlock::Image(_) => text.push_str("[image omitted: not supported]"),
            acp::ContentBlock::Audio(_) => text.push_str("[audio omitted: not supported]"),
            _ => text.push_str("[content omitted: not supported]"),
        }
    }
    text.push_str(&context);
    text
}

/// A `file://` URI as a plain path (the tools accept absolute paths inside the workspace); other URIs as is.
fn uri_label(uri: &str) -> String {
    let Some(rest) = uri.strip_prefix("file://") else {
        return uri.to_owned();
    };
    // `file://localhost/x` and `file:///x` both mean `/x`; drop any `#L10` or `?query` suffix.
    let path = rest.strip_prefix("localhost").unwrap_or(rest);
    let path = path.split(['#', '?']).next().unwrap_or(path);
    let decoded = percent_decode(path);
    // `file:///C:/x` on Windows.
    match decoded.as_bytes() {
        [b'/', drive, b':', ..] if drive.is_ascii_alphabetic() => decoded[1..].to_owned(),
        _ => decoded,
    }
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && let Some(byte) = bytes
                .get(i + 1..i + 3)
                .and_then(|h| std::str::from_utf8(h).ok())
                .and_then(|h| u8::from_str_radix(h, 16).ok())
        {
            out.push(byte);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(s: &str) -> acp::ContentBlock {
        acp::ContentBlock::Text(acp::TextContent::new(s))
    }

    #[test]
    fn mentions_become_paths_and_embedded_files_become_context() {
        let prompt = [
            text("Compare "),
            acp::ContentBlock::ResourceLink(acp::ResourceLink::new(
                "a.rs",
                "file:///work/my%20dir/a.rs",
            )),
            text(" with "),
            acp::ContentBlock::Resource(acp::EmbeddedResource::new(
                acp::EmbeddedResourceResource::TextResourceContents(
                    acp::TextResourceContents::new("fn b() {}\n", "file:///work/b.rs#L1"),
                ),
            )),
            text("."),
            acp::ContentBlock::Image(acp::ImageContent::new("AAAA", "image/png")),
        ];
        assert_eq!(
            prompt_text(&prompt),
            "Compare @/work/my dir/a.rs with @/work/b.rs.[image omitted: not supported]\
             \n\n<context source=\"/work/b.rs\">\nfn b() {}\n</context>"
        );
    }

    #[test]
    fn uri_labels() {
        assert_eq!(uri_label("file:///C:/src/x.rs"), "C:/src/x.rs");
        assert_eq!(uri_label("file://localhost/etc/hosts"), "/etc/hosts");
        assert_eq!(uri_label("https://example.com/a"), "https://example.com/a");
        assert_eq!(percent_decode("%E2%9C%93 ok %zz"), "✓ ok %zz");
    }
}
