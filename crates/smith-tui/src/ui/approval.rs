//! The approval popup.

use super::*;

pub(super) fn approval_body_lines(
    request: &smith_core::ApprovalRequest,
    inner_width: usize,
    area_height: u16,
    palette: Palette,
) -> Vec<Line<'static>> {
    let mut lines: Vec<Line<'static>> = Vec::new();
    for l in wrap_words(&printable(&request.title), inner_width) {
        lines.push(Line::from(l).bold());
    }
    lines.push(Line::default());
    for l in wrap_words(&printable(&request.reason), inner_width) {
        // Outside the sandbox, the reason (the model's justification) is what the user decides on.
        lines.push(if request.unsandboxed {
            Line::from(l).fg(palette.err)
        } else {
            Line::from(l).style(palette.dim())
        });
    }
    let input = serde_json::to_string_pretty(&request.input).unwrap_or_default();
    let room = (area_height as usize)
        .saturating_sub(lines.len() + 9)
        .clamp(3, 24);
    if let Some(diff) = &request.preview {
        lines.push(Line::default());
        let rows: Vec<&str> = diff.lines().collect();
        for row in rows.iter().take(room) {
            lines.push(
                Line::from(truncate(&printable(row), inner_width))
                    .style(line_style(diff_kind(row), palette)),
            );
        }
        if rows.len() > room {
            lines.push(
                Line::from(format!(
                    "… {} more lines: [v] shows them all",
                    rows.len() - room
                ))
                .style(palette.dim()),
            );
        }
    } else if input != "{}" && input != "null" {
        lines.push(Line::default());
        let input_lines: Vec<&str> = input.lines().collect();
        for l in input_lines.iter().take(8) {
            lines.push(Line::from(truncate(&printable(l), inner_width)).fg(palette.info));
        }
        if input_lines.len() > 8 {
            lines.push(
                Line::from(format!("… {} more lines", input_lines.len() - 8)).style(palette.dim()),
            );
        }
    }
    lines.push(Line::default());
    lines
}

pub(super) fn approval_button_row(
    pending: &crate::app::Pending,
    inner_width: usize,
    palette: Palette,
    lines: &mut Vec<Line<'static>>,
) -> Vec<(usize, usize, usize, ApprovalButton)> {
    let request = &pending.request;
    let mut buttons: Vec<(ApprovalButton, &'static str, String, ratatui::style::Color)> =
        Vec::new();
    if pending.feedback_open {
        let prompt = truncate(
            &printable(&pending.feedback),
            inner_width.saturating_sub(14).max(1),
        );
        lines.push(Line::from(vec![
            Span::styled("Feedback: ", palette.accent().bold()),
            Span::raw(prompt),
            Span::styled("▏", palette.accent()),
        ]));
        buttons.push((
            ApprovalButton::SendFeedback,
            "[Enter]",
            "deny & send".into(),
            palette.err,
        ));
        buttons.push((
            ApprovalButton::CancelFeedback,
            "[Esc]",
            "back".into(),
            palette.accent,
        ));
    } else {
        buttons.push((ApprovalButton::Allow, "[y]", "allow".into(), palette.ok));
        if request.preview.is_some() {
            buttons.push((
                ApprovalButton::ViewDiff,
                "[v]",
                "view diff".into(),
                palette.accent,
            ));
        }
        if let Some(scope) = &request.scope {
            buttons.push((
                ApprovalButton::Always,
                "[a]",
                format!("always allow {}", truncate(&printable(scope), 30)),
                palette.ok,
            ));
        }
        buttons.push((
            ApprovalButton::Feedback,
            "[f]",
            "deny with feedback".into(),
            palette.warn,
        ));
        buttons.push((ApprovalButton::Deny, "[n]", "deny".into(), palette.err));
    }

    let pill_bg = if palette.no_color {
        Style::new()
    } else {
        Style::new().bg(palette.user_band)
    };
    let mut placed: Vec<(usize, usize, usize, ApprovalButton)> = Vec::new();
    let mut row_spans: Vec<Span<'static>> = Vec::new();
    let mut col = 0usize;
    for (button, key, label, color) in buttons {
        let max_label = inner_width.saturating_sub(key.width() + 3).max(1);
        let label = truncate(&label, max_label);
        let key_span = Span::styled(format!(" {key} "), pill_bg.fg(color).bold());
        let label_span = Span::styled(format!("{label} "), pill_bg);
        let pill_w = key_span.width() + label_span.width();
        if col > 0 && col + 1 + pill_w > inner_width {
            lines.push(Line::from(std::mem::take(&mut row_spans)));
            col = 0;
        }
        if col > 0 {
            row_spans.push(Span::raw(" "));
            col += 1;
        }
        placed.push((lines.len(), col, pill_w, button));
        row_spans.push(key_span);
        row_spans.push(label_span);
        col += pill_w;
    }
    if !row_spans.is_empty() {
        lines.push(Line::from(row_spans));
    }
    placed
}

pub(super) fn draw_approval(frame: &mut Frame, app: &mut App, area: Rect, palette: Palette) {
    let Some(pending) = &app.pending else {
        return;
    };
    let request = &pending.request;
    let width = area.width.saturating_sub(4).clamp(20, 90);
    let inner_width = width.saturating_sub(4) as usize;
    let mut lines = approval_body_lines(request, inner_width, area.height, palette);
    let placed = approval_button_row(pending, inner_width, palette, &mut lines);

    let height = u16::try_from(lines.len())
        .unwrap_or(u16::MAX)
        .saturating_add(2)
        .min(area.height);
    let popup = area.centered(Constraint::Length(width), Constraint::Length(height));
    let block = if request.unsandboxed {
        Block::bordered()
            .title(" Allow this OUTSIDE the sandbox? ".bold())
            .border_style(Style::new().fg(palette.err))
    } else {
        Block::bordered()
            .title(" Allow this? ")
            .border_style(Style::new().fg(palette.warn))
    };
    let inner = block.inner(popup);
    frame.render_widget(Clear, popup);
    frame.render_widget(Paragraph::new(lines).block(block), popup);

    for (line_idx, x_off, pill_w, button) in placed {
        if line_idx < inner.height as usize && x_off < inner.width as usize {
            let w = u16::try_from(pill_w)
                .unwrap_or(u16::MAX)
                .min(inner.width.saturating_sub(x_off as u16));
            if w > 0 {
                app.approval_buttons.push((
                    Rect::new(inner.x + x_off as u16, inner.y + line_idx as u16, w, 1),
                    button,
                ));
            }
        }
    }
}
