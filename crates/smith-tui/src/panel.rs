//! The side panel (F2 or `/panel`): the model and how fast it answers, what the local server running it has
//! loaded, and how busy the machine is. It refreshes every couple of seconds, and only while it's shown.

use std::collections::VecDeque;
use std::process::Command;

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Paragraph};

use smith_core::SessionInfo;

use crate::app::{App, Status};
use crate::appearance::Palette;
use crate::text::{printable, short_count, truncate};

/// Default columns the side panel takes.
pub const WIDTH: u16 = 34;
/// Minimum columns the side panel can be resized down to.
pub const MIN_WIDTH: u16 = 24;
/// Maximum columns the side panel can be resized up to.
pub const MAX_WIDTH: u16 = 60;
/// Windows narrower than this show the side panel as a slide-over drawer instead of docking it.
pub const MIN_WINDOW: u16 = 100;
/// Samples kept for the history graphs.
const HISTORY: usize = 20;

/// What a local model server reports.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Server {
    /// "LM Studio", "Ollama", "llama.cpp" or "local server".
    pub kind: String,
    pub url: String,
    /// The models it has loaded.
    pub models: Vec<LoadedModel>,
}

/// A model a local server has loaded.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LoadedModel {
    pub id: String,
    /// Its size (on disk for LM Studio, in memory for Ollama).
    pub size_bytes: Option<u64>,
    /// How much of it is in GPU memory (Ollama).
    pub gpu_bytes: Option<u64>,
    /// The context it was loaded with.
    pub context: Option<u64>,
    pub quantization: Option<String>,
    /// When it unloads if left idle.
    pub unloads_in_secs: Option<u64>,
}

/// One reading of the machine.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Machine {
    pub cpu_percent: f32,
    pub memory_used: u64,
    pub memory_total: u64,
    pub gpu: Option<Gpu>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Gpu {
    pub busy_percent: u32,
    /// Memory the GPU is using, and its own total when it has one (Apple's GPUs share the RAM).
    pub memory_used: Option<u64>,
    pub memory_total: Option<u64>,
}

/// What the panel shows, shared by all chats.
#[derive(Debug)]
pub struct Panel {
    pub shown: bool,
    /// Current docked/drawer width in columns (resizable by dragging its left border or `Alt+[` / `Alt+]`).
    pub width: u16,
    /// First visible row inside the panel when its contents exceed the window height.
    pub scroll: usize,
    /// Whether the user is currently dragging the panel's left border to resize it.
    pub dragging: bool,
    pub machine: Option<Machine>,
    cpu: VecDeque<u32>,
    gpu: VecDeque<u32>,
    /// The server running `server_for` (a `provider/model`), as it last answered.
    pub server: Option<Result<Server, String>>,
    pub server_for: String,
    /// This workspace's saved conversations, newest first, and whether to read them again.
    pub recent: Vec<SessionInfo>,
    pub recent_stale: bool,
    /// The saved conversations open in a chat (left out of `recent`).
    pub open: Vec<String>,
}

impl Default for Panel {
    fn default() -> Self {
        Self {
            shown: false,
            width: WIDTH,
            scroll: 0,
            dragging: false,
            machine: None,
            cpu: VecDeque::new(),
            gpu: VecDeque::new(),
            server: None,
            server_for: String::new(),
            recent: Vec::new(),
            recent_stale: false,
            open: Vec::new(),
        }
    }
}

/// What a click on a panel line does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// Open the `/context` page.
    Context,
    /// Switch to the chat at this index.
    Chat(usize),
    /// Open this saved conversation in a new chat.
    Saved(String),
}

/// Saved conversations listed at most.
const RECENT: usize = 5;

/// `then` (unix seconds) as a short age: "now", "5m", "3h", "2d".
fn age(now: u64, then: u64) -> String {
    match now.saturating_sub(then) {
        0..60 => "now".into(),
        s @ 60..3600 => format!("{}m", s / 60),
        s @ 3600..86_400 => format!("{}h", s / 3600),
        s => format!("{}d", s / 86_400),
    }
}

impl Panel {
    pub fn record(&mut self, machine: Machine) {
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        push(
            &mut self.cpu,
            machine.cpu_percent.round().clamp(0.0, 100.0) as u32,
        );
        if let Some(gpu) = &machine.gpu {
            push(&mut self.gpu, gpu.busy_percent.min(100));
        }
        self.machine = Some(machine);
    }

    /// Sets the panel's width, clamped to `[MIN_WIDTH, MAX_WIDTH]` and leaving room for the main chat.
    pub fn set_width(&mut self, desired: u16, screen_width: u16) {
        let max = MAX_WIDTH.min(screen_width.saturating_sub(40).max(MIN_WIDTH));
        self.width = desired.clamp(MIN_WIDTH, max);
    }

    /// Widens (positive) or narrows (negative) the panel by `delta` columns.
    pub fn nudge_width(&mut self, delta: i16, screen_width: u16) {
        let next = i32::from(self.width) + i32::from(delta);
        let desired = u16::try_from(next.clamp(0, i32::from(u16::MAX))).unwrap_or(MIN_WIDTH);
        self.set_width(desired, screen_width);
    }

    /// Scrolls the panel up (positive) or down (negative) by `lines`.
    pub fn scroll_lines(&mut self, lines: isize) {
        let n = lines.unsigned_abs();
        if lines > 0 {
            self.scroll = self.scroll.saturating_sub(n);
        } else {
            self.scroll = self.scroll.saturating_add(n);
        }
    }
}

fn push(history: &mut VecDeque<u32>, value: u32) {
    if history.len() == HISTORY {
        history.pop_front();
    }
    history.push_back(value);
}

/// Reads the machine; keeps what's needed between readings (CPU use is measured between two).
pub struct Sampler {
    /// `None` when the OS wouldn't say.
    system: Option<sysinfo::System>,
    /// Whether a GPU reading worked last time: `Some(false)` stops asking.
    gpu_works: Option<bool>,
}

impl Default for Sampler {
    fn default() -> Self {
        Self::new()
    }
}

impl Sampler {
    pub fn new() -> Self {
        let mut system = sysinfo::System::new().ok();
        if let Some(system) = &mut system {
            system.refresh_cpu_usage();
        }
        Self {
            system,
            gpu_works: None,
        }
    }

    /// A reading. Blocking: it may run `ioreg` or `nvidia-smi`.
    pub fn sample(&mut self) -> Machine {
        let (cpu_percent, memory_used, memory_total) = match &mut self.system {
            Some(system) => {
                system.refresh_cpu_usage();
                system.refresh_memory();
                (
                    system.global_cpu_usage(),
                    system.used_memory(),
                    system.total_memory(),
                )
            }
            None => (0.0, 0, 0),
        };
        let gpu = if self.gpu_works == Some(false) {
            None
        } else {
            let gpu = read_gpu();
            self.gpu_works = Some(gpu.is_some());
            gpu
        };
        Machine {
            cpu_percent,
            memory_used,
            memory_total,
            gpu,
        }
    }
}

/// Runs a short-lived probe command (`ioreg`, `nvidia-smi`) with a hard timeout so a wedged driver
/// never blocks the background sampler thread.
fn probe_stdout(program: &str, args: &[&str]) -> Option<String> {
    use std::io::Read;
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let pipe = child.stdout.take()?;
    let reader = std::thread::spawn(move || -> Vec<u8> {
        let mut buf = Vec::new();
        let _ = pipe.take(512 * 1024).read_to_end(&mut buf);
        buf
    });
    let deadline = Instant::now() + Duration::from_secs(2);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(20));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = reader.join();
                return None;
            }
        }
    };
    let bytes = reader.join().ok()?;
    status
        .success()
        .then(|| String::from_utf8_lossy(&bytes).into_owned())
}

#[cfg(target_os = "macos")]
fn read_gpu() -> Option<Gpu> {
    // The GPU driver's statistics, readable without root.
    let out = probe_stdout("/usr/sbin/ioreg", &["-r", "-c", "IOAccelerator", "-d", "1"])?;
    parse_ioreg(&out)
}

#[cfg(not(target_os = "macos"))]
fn read_gpu() -> Option<Gpu> {
    nvidia_smi().or_else(amd_sysfs)
}

/// `"Device Utilization %"=91` and `"In use system memory"=711753728` from `ioreg`'s output.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn parse_ioreg(text: &str) -> Option<Gpu> {
    let number = |key: &str| -> Option<u64> {
        let at = text.find(&format!("\"{key}\"="))? + key.len() + 3;
        let digits: String = text[at..]
            .chars()
            .take_while(char::is_ascii_digit)
            .collect();
        digits.parse().ok()
    };
    let busy = number("Device Utilization %")?;
    Some(Gpu {
        busy_percent: u32::try_from(busy).unwrap_or(100),
        memory_used: number("In use system memory"),
        memory_total: None,
    })
}

#[cfg(not(target_os = "macos"))]
fn nvidia_smi() -> Option<Gpu> {
    let out = probe_stdout(
        "nvidia-smi",
        &[
            "--query-gpu=utilization.gpu,memory.used,memory.total",
            "--format=csv,noheader,nounits",
        ],
    )?;
    parse_nvidia(&out)
}

/// `91, 5000, 8192` (percent, MiB, MiB): the first GPU's line.
#[cfg_attr(target_os = "macos", allow(dead_code))]
fn parse_nvidia(text: &str) -> Option<Gpu> {
    let line = text.lines().next()?;
    let mut fields = line.split(',').map(|f| f.trim().parse::<u64>().ok());
    let busy = fields.next()??;
    let mib = |v: Option<Option<u64>>| v.flatten().and_then(|m| m.checked_mul(1024 * 1024));
    Some(Gpu {
        busy_percent: u32::try_from(busy).unwrap_or(100),
        memory_used: mib(fields.next()),
        memory_total: mib(fields.next()),
    })
}

#[cfg(target_os = "linux")]
fn amd_sysfs() -> Option<Gpu> {
    let entries = std::fs::read_dir("/sys/class/drm").ok()?;
    for entry in entries.flatten() {
        let device = entry.path().join("device");
        let read = |name: &str| -> Option<u64> {
            std::fs::read_to_string(device.join(name))
                .ok()?
                .trim()
                .parse()
                .ok()
        };
        if let Some(busy) = read("gpu_busy_percent") {
            return Some(Gpu {
                busy_percent: u32::try_from(busy).unwrap_or(100),
                memory_used: read("mem_info_vram_used"),
                memory_total: read("mem_info_vram_total"),
            });
        }
    }
    None
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn amd_sysfs() -> Option<Gpu> {
    None
}

const GB: f64 = 1_000_000_000.0;
const GIB: f64 = 1_073_741_824.0;

/// Sizes of model files, as their servers count them (decimal).
#[allow(clippy::cast_precision_loss)]
fn gb(bytes: u64) -> String {
    format!("{:.1} GB", bytes as f64 / GB)
}

/// Memory, as the OS counts it (binary).
#[allow(clippy::cast_precision_loss)]
fn gib(bytes: u64) -> String {
    let v = bytes as f64 / GIB;
    if v >= 10.0 {
        format!("{v:.0}")
    } else {
        format!("{v:.1}")
    }
}

/// `values` (percents) as a little bar graph.
fn graph(values: &VecDeque<u32>) -> String {
    const BARS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
    values
        .iter()
        .map(|&v| BARS[(v.min(100) as usize * (BARS.len() - 1) + 50) / 100])
        .collect()
}

fn level_style(percent: u64, palette: Palette) -> Style {
    match percent {
        85.. => Style::new().fg(palette.err),
        60.. => Style::new().fg(palette.warn),
        _ => Style::new(),
    }
}

/// The loaded model that is `model` (the part after `provider/`).
fn current<'a>(server: &'a Server, model: &str) -> Option<&'a LoadedModel> {
    server
        .models
        .iter()
        .find(|m| m.id == model || m.id == format!("{model}:latest"))
}

/// The panel's lines for `app` (the shown chat) and `panel`, `width` columns wide and at most `height` rows, with
/// what a click on each does.
pub fn lines(
    app: &App,
    panel: &Panel,
    width: usize,
    height: usize,
    now: u64,
) -> (Vec<Line<'static>>, Vec<Option<Target>>) {
    let palette = Palette::from(app.appearance);
    let status: &Status = &app.status;
    let busy = app.busy;
    let heading = |text: &str| Line::from(Span::styled(text.to_owned(), palette.accent().bold()));
    let dim = palette.dim();
    let row = |label: &str, value: String, style: Style| {
        Line::from(vec![
            Span::styled(format!("{label:<8}"), dim),
            Span::styled(value, style),
        ])
    };
    let fit = |s: &str| truncate(&printable(s), width);
    let mut out = vec![heading("Model")];
    out.push(Line::from(fit(&status.model)));
    out.push(row(
        "effort",
        status
            .effort
            .map_or("model default", |e| e.as_str())
            .to_owned(),
        Style::default(),
    ));
    let model = status.model.split_once('/').map_or("", |(_, m)| m);
    let server = match &panel.server {
        Some(Ok(server)) if panel.server_for == status.model => Some(server),
        _ => None,
    };
    let loaded = server.and_then(|s| current(s, model));
    match status.speed {
        Some(speed) => {
            let rate = speed
                .tokens_per_second
                .map_or_else(|| "—".to_owned(), |r| format!("{r:.1} tok/s"));
            out.push(row("speed", rate, Style::new()));
            #[allow(clippy::cast_precision_loss)]
            let wait = speed.first_token_ms as f64 / 1000.0;
            out.push(row("first", format!("{wait:.1} s"), Style::new()));
        }
        None => out.push(row(
            "speed",
            if busy { "answering…" } else { "—" }.into(),
            dim,
        )),
    }
    let configured = status.context.and_then(|(_, w)| w);
    let window = loaded.and_then(|m| m.context).or(configured);
    if let Some((used, _)) = status.context {
        let value = match window {
            Some(w) if w > 0 => {
                let percent = used.saturating_mul(100) / w;
                out.push(row(
                    "context",
                    format!("{} / {}  {percent}%", short_count(used), short_count(w)),
                    level_style(percent, palette),
                ));
                None
            }
            _ => Some(short_count(used)),
        };
        if let Some(value) = value {
            out.push(row("context", value, Style::new()));
        }
    }
    // What fills the window, under the gauge: a click opens the whole page.
    let context_start = out.len();
    if let Some(b) = &app.context {
        out.extend(context_lines(b, width, palette));
    }
    let context_rows = out.len() - context_start;
    if let (Some(real), Some(set)) = (loaded.and_then(|m| m.context), configured)
        && real != set
    {
        out.push(Line::from(Span::styled(
            fit(&format!(
                "config {}, loaded {}",
                short_count(set),
                short_count(real)
            )),
            Style::new().fg(palette.warn),
        )));
    }

    match &panel.server {
        Some(Ok(server)) if panel.server_for == status.model => {
            out.push(Line::default());
            let url = server
                .url
                .split_once("://")
                .map_or(server.url.as_str(), |(_, r)| r);
            out.push(Line::from(vec![
                Span::styled(server.kind.clone(), palette.accent().bold()),
                Span::styled(format!("  {}", fit(url)), dim),
            ]));
            if server.models.is_empty() {
                out.push(Line::from(Span::styled("nothing loaded", dim)));
            }
            // The current model first.
            let mut models: Vec<&LoadedModel> = server.models.iter().collect();
            models.sort_by_key(|m| !(m.id == model || m.id == format!("{model}:latest")));
            for m in models {
                let mine = loaded.is_some_and(|l| std::ptr::eq(l, m));
                let name = m.id.rsplit('/').next().unwrap_or(&m.id);
                let mut first = vec![Span::styled(
                    fit(name),
                    if mine {
                        Style::new().add_modifier(Modifier::BOLD)
                    } else {
                        Style::new()
                    },
                )];
                if let Some(q) = &m.quantization {
                    first.push(Span::styled(format!("  {}", printable(q)), dim));
                }
                out.push(Line::from(first));
                let mut facts = Vec::new();
                if let Some(size) = m.size_bytes {
                    facts.push(gb(size));
                }
                if let Some(gpu) = m.gpu_bytes {
                    facts.push(format!("{} on GPU", gb(gpu)));
                }
                if let Some(context) = m.context {
                    facts.push(format!("{} context", short_count(context)));
                }
                if !facts.is_empty() {
                    out.push(Line::from(Span::styled(fit(&facts.join(" · ")), dim)));
                }
                if let Some(secs) = m.unloads_in_secs {
                    out.push(Line::from(Span::styled(
                        format!("unloads in {} min", secs.div_ceil(60)),
                        dim,
                    )));
                }
            }
        }
        Some(Err(e)) if panel.server_for == status.model => {
            out.push(Line::default());
            out.push(heading("Local server"));
            out.push(Line::from(Span::styled(
                fit(e),
                Style::new().fg(palette.err),
            )));
        }
        _ => {}
    }

    out.push(Line::default());
    out.push(heading("Machine"));
    match &panel.machine {
        Some(m) => {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let cpu = m.cpu_percent.round().max(0.0) as u64;
            out.push(Line::from(vec![
                Span::styled(format!("{:<8}", "CPU"), dim),
                Span::styled(format!("{cpu:>3}%  "), level_style(cpu, palette)),
                Span::styled(graph(&panel.cpu), Style::new().fg(palette.ok)),
            ]));
            if let Some(gpu) = &m.gpu {
                let busy = u64::from(gpu.busy_percent);
                out.push(Line::from(vec![
                    Span::styled(format!("{:<8}", "GPU"), dim),
                    Span::styled(format!("{busy:>3}%  "), level_style(busy, palette)),
                    Span::styled(graph(&panel.gpu), Style::new().fg(Color::Magenta)),
                ]));
            }
            if let Some(percent) = m
                .memory_used
                .saturating_mul(100)
                .checked_div(m.memory_total)
            {
                out.push(row(
                    "memory",
                    format!(
                        "{} / {} GB  {percent}%",
                        gib(m.memory_used),
                        gib(m.memory_total)
                    ),
                    level_style(percent, palette),
                ));
            }
            if let Some(gpu) = &m.gpu
                && let Some(used) = gpu.memory_used
            {
                let value = match gpu.memory_total {
                    Some(total) => format!("{} / {} GB", gib(used), gib(total)),
                    None => format!("{} GB", gib(used)),
                };
                out.push(row("GPU mem", value, Style::new()));
            }
        }
        None => out.push(Line::from(Span::styled("reading…", dim))),
    }

    // The to-do list first, when there is one: what the agent is doing. Then the chats, to switch to; saved
    // conversations fill what room is left.
    let mut top: Vec<(Line<'static>, Option<Target>)> =
        goal_lines(app.goal.as_ref(), width, palette, heading)
            .into_iter()
            .chain(todo_lines(&app.todos, width, palette, heading))
            .map(|line| (line, None))
            .collect();
    top.push((heading("Chats"), None));
    for (i, tab) in app.tabs.iter().enumerate() {
        let mark = if tab.asking {
            " ?"
        } else if tab.busy {
            " ●"
        } else {
            ""
        };
        let style = if i == app.active_tab {
            palette.accent().bold()
        } else {
            Style::new()
        };
        let name = format!("{} {}{mark}", i + 1, printable(&tab.name));
        let model = tab.model.rsplit('/').next().unwrap_or_default();
        let room = width.saturating_sub(name.chars().count() + 2);
        let line = Line::from(vec![
            Span::styled(name, style),
            Span::styled(format!("  {}", truncate(&printable(model), room)), dim),
        ]);
        top.push((line, Some(Target::Chat(i))));
    }
    let recent: Vec<&SessionInfo> = panel
        .recent
        .iter()
        .filter(|s| !panel.open.contains(&s.id))
        .collect();
    // Rows left once the chats, the label, the blank line and the rest are in.
    let room = height.saturating_sub(top.len() + 2 + out.len()).min(RECENT);
    if !recent.is_empty() && room > 0 {
        top.push((
            Line::from(Span::styled("saved · a click opens one", dim)),
            None,
        ));
        for saved in recent.into_iter().take(room) {
            let age = age(now, saved.updated);
            let title = truncate(
                &printable(&saved.title),
                width.saturating_sub(age.len() + 1),
            );
            let pad = width.saturating_sub(title.chars().count() + age.len());
            let line = Line::from(vec![
                Span::raw(title),
                Span::styled(format!("{}{age}", " ".repeat(pad)), dim),
            ]);
            top.push((line, Some(Target::Saved(saved.id.clone()))));
        }
    }
    top.push((Line::default(), None));
    if top.len() + out.len() + 2 <= height {
        out.push(Line::default());
        out.push(Line::from(Span::styled("F2 or /panel hides this", dim)));
    }
    let (mut lines, mut targets): (Vec<_>, Vec<_>) = top.into_iter().unzip();
    targets.extend((0..out.len()).map(|i| {
        (i >= context_start && i < context_start + context_rows).then_some(Target::Context)
    }));
    lines.extend(out);
    let (out, targets) = (lines, targets);
    (out, targets)
}

/// The panel's share of the context breakdown: a bar, then a row per category with its tokens and percent of
/// the window (the percent drops first when the panel is narrow). Categories with nothing in them are left out.
fn context_lines(
    b: &smith_core::ContextBreakdown,
    width: usize,
    palette: Palette,
) -> Vec<Line<'static>> {
    use smith_core::PartKind;

    use smith_core::{FREE, RESERVED, context_bar as bar, context_glyph as glyph};

    let dim = palette.dim();
    let short = |kind: PartKind| match kind {
        PartKind::SystemPrompt => "System",
        PartKind::ProjectInstructions => "AGENTS.md",
        PartKind::Tools => "Tools",
        PartKind::McpTools => "MCP tools",
        PartKind::Skills => "Skills",
        PartKind::Prompts => "Prompts",
        PartKind::Replies => "Replies",
        PartKind::ToolCalls => "Tool calls",
        PartKind::ToolResults => "Results",
        PartKind::Images => "Images",
        PartKind::DeferredTools => "Not loaded",
    };
    let with_percent = width >= 28;
    let row = |mark: char, name: &str, tokens: u64, style: Style| {
        let mut text = format!("{mark} {name:<11}{:>6}", short_count(tokens));
        if with_percent && let Some(p) = b.percent(tokens) {
            text.push_str(&format!(" {p:>3}%"));
        }
        Line::from(Span::styled(truncate(&text, width), style))
    };
    let mut out = vec![Line::from(Span::styled(
        format!("[{}]", bar(b, width.saturating_sub(2).max(1))),
        dim,
    ))];
    out.extend(
        b.parts
            .iter()
            .map(|p| row(glyph(p.kind), short(p.kind), p.tokens, Style::new())),
    );
    if b.window.is_some() {
        out.push(row(RESERVED, "Reserved", b.reserved, dim));
        out.push(row(FREE, "Free", b.free().unwrap_or(0), dim));
    }
    out
}

/// The "Goal" section: the round, the goal (two lines at most) and where it stands. Empty without a goal.
fn goal_lines(
    goal: Option<&crate::app::GoalView>,
    width: usize,
    palette: Palette,
    heading: impl Fn(&str) -> Line<'static>,
) -> Vec<Line<'static>> {
    let Some(goal) = goal else {
        return Vec::new();
    };
    let mut out = vec![heading(&format!(
        "Goal · round {} of {}",
        goal.round, goal.max_rounds
    ))];
    let wrapped = wrap_words(&printable(&goal.text), width);
    let more = wrapped.len() > 2;
    for (i, line) in wrapped.into_iter().take(2).enumerate() {
        out.push(Line::from(if i == 1 && more {
            truncate(&format!("{line} …"), width)
        } else {
            line
        }));
    }
    let style = match goal.state {
        smith_core::GoalState::Met => Style::new().fg(palette.ok),
        smith_core::GoalState::Blocked { .. } | smith_core::GoalState::Stopped { .. } => {
            Style::new().fg(palette.warn)
        }
        _ => palette.dim(),
    };
    let state = if goal.active || !matches!(goal.state, smith_core::GoalState::NotYet { .. }) {
        crate::app::goal_state(&goal.state)
    } else {
        "stopped".to_owned()
    };
    out.push(Line::from(Span::styled(
        truncate(&printable(&state), width),
        style,
    )));
    out.push(Line::default());
    out
}

/// `text` in lines of at most `width` characters, broken at spaces.
fn wrap_words(text: &str, width: usize) -> Vec<String> {
    let mut lines = Vec::new();
    let mut line = String::new();
    for word in text.split_whitespace() {
        if !line.is_empty() && line.chars().count() + 1 + word.chars().count() > width {
            lines.push(truncate(&std::mem::take(&mut line), width));
        }
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(word);
    }
    if !line.is_empty() {
        lines.push(truncate(&line, width));
    }
    lines
}

/// At most this many to-do rows; finished items fold into one line first.
const TODO_ROWS: usize = 10;

/// The "To-do" section: a heading with the progress, then the items. Empty without a list.
fn todo_lines(
    todos: &[smith_core::Todo],
    width: usize,
    palette: Palette,
    heading: impl Fn(&str) -> Line<'static>,
) -> Vec<Line<'static>> {
    use smith_core::TodoStatus;
    if todos.is_empty() {
        return Vec::new();
    }
    let mut out = vec![heading(&format!(
        "To-do · {}",
        smith_core::todo_progress(todos)
    ))];
    let item = |t: &smith_core::Todo| {
        let (mark, style) = match t.status {
            TodoStatus::Completed => ("✓ ", palette.dim()),
            TodoStatus::InProgress => ("▶ ", Style::new().fg(palette.warn).bold()),
            TodoStatus::Pending => ("○ ", Style::new()),
        };
        let text = truncate(&printable(&t.content), width.saturating_sub(2));
        Line::from(vec![Span::styled(mark, style), Span::styled(text, style)])
    };
    // Too long: fold the finished items that come before the first unfinished one.
    let leading_done = if todos.len() > TODO_ROWS {
        todos
            .iter()
            .take_while(|t| t.status == TodoStatus::Completed)
            .count()
    } else {
        0
    };
    if leading_done > 0 {
        out.push(Line::from(Span::styled(
            format!("✓ {leading_done} done"),
            palette.dim(),
        )));
    }
    let rest = &todos[leading_done..];
    let room = TODO_ROWS.saturating_sub(usize::from(leading_done > 0));
    let shown = if rest.len() > room {
        room - 1
    } else {
        rest.len()
    };
    out.extend(rest[..shown].iter().map(item));
    if shown < rest.len() {
        out.push(Line::from(Span::styled(
            format!("… {} more", rest.len() - shown),
            palette.dim(),
        )));
    }
    out.push(Line::default());
    out
}

/// Where the panel's text goes in `area`: right of its rule when docked, or inside its box as a drawer.
pub fn inner_for(area: Rect, drawer: bool) -> Rect {
    if drawer {
        Rect {
            x: area.x + 2,
            y: area.y + 1,
            width: area.width.saturating_sub(3),
            height: area.height.saturating_sub(2),
        }
    } else {
        Rect {
            x: area.x + 2,
            width: area.width.saturating_sub(2),
            ..area
        }
    }
}

/// What a click at `column`, `row` does, when the panel is drawn in `area`.
pub fn target_at(
    area: Rect,
    drawer: bool,
    app: &App,
    panel: &Panel,
    column: u16,
    row: u16,
) -> Option<Target> {
    let inner = inner_for(area, drawer);
    if column < inner.x
        || column >= inner.x + inner.width
        || row < inner.y
        || row >= inner.y + inner.height
    {
        return None;
    }
    let (_, targets) = lines(
        app,
        panel,
        usize::from(inner.width).max(1),
        usize::from(inner.height),
        smith_core::unix_now(),
    );
    let max_scroll = targets.len().saturating_sub(usize::from(inner.height));
    let scroll = panel.scroll.min(max_scroll);
    targets
        .get(scroll + usize::from(row - inner.y))
        .cloned()
        .flatten()
}

/// Draws the panel in `area`: with a resizable left rule when docked, or as a floating drawer on narrow windows.
pub fn draw(frame: &mut Frame, area: Rect, app: &App, panel: &mut Panel, drawer: bool) {
    let palette = Palette::from(app.appearance);
    let inner = inner_for(area, drawer);
    let width = usize::from(inner.width).max(1);
    let height = usize::from(inner.height);
    let (all_lines, _) = lines(app, panel, width, height, smith_core::unix_now());
    let max_scroll = all_lines.len().saturating_sub(height);
    panel.scroll = panel.scroll.min(max_scroll);
    let border_style = if panel.dragging || drawer {
        palette.accent()
    } else {
        palette.dim()
    };
    if drawer {
        frame.render_widget(Clear, area);
        let hint = if max_scroll > 0 {
            " wheel scroll · F2 / Esc closes "
        } else {
            " F2 / Esc closes "
        };
        let block = Block::bordered()
            .border_type(BorderType::Rounded)
            .title(" Panel ")
            .title_bottom(Line::from(hint).style(palette.dim()))
            .border_style(border_style);
        frame.render_widget(block, area);
    } else {
        let block = Block::new()
            .borders(Borders::LEFT)
            .border_style(border_style);
        frame.render_widget(block, area);
    }
    let visible: Vec<Line<'static>> = all_lines
        .into_iter()
        .skip(panel.scroll)
        .take(height)
        .map(|l| {
            // Lines are built to fit; cut any that don't rather than wrap them.
            if l.width() <= width {
                l
            } else {
                let text: String = l.spans.iter().map(|s| s.content.as_ref()).collect();
                Line::from(truncate(&text, width))
            }
        })
        .collect();
    frame.render_widget(Paragraph::new(visible), inner);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_gpu_statistics() {
        let ioreg = r#"| "PerformanceStatistics" = {"In use system memory"=711753728,"Device Utilization %"=91}"#;
        assert_eq!(
            parse_ioreg(ioreg),
            Some(Gpu {
                busy_percent: 91,
                memory_used: Some(711_753_728),
                memory_total: None
            })
        );
        assert_eq!(parse_ioreg("nothing here"), None);
        let gpu = parse_nvidia("37, 5000, 8192\n12, 1, 2\n").expect("gpu");
        assert_eq!(gpu.busy_percent, 37);
        assert_eq!(gpu.memory_total, Some(8192 * 1024 * 1024));
        assert_eq!(parse_nvidia("[N/A], 1, 2"), None);
    }

    #[test]
    fn history_graph_and_sizes() {
        let mut panel = Panel::default();
        for v in [0.0, 50.0, 100.0] {
            panel.record(Machine {
                cpu_percent: v,
                ..Machine::default()
            });
        }
        assert_eq!(graph(&panel.cpu), "▁▅█");
        for _ in 0..30 {
            panel.record(Machine::default());
        }
        assert_eq!(panel.cpu.len(), HISTORY);
        assert_eq!(gb(6_861_915_950), "6.9 GB");
        assert_eq!(gib(17_179_869_184), "16");
    }

    fn text(lines: &[Line<'_>]) -> Vec<String> {
        lines
            .iter()
            .map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect())
            .collect()
    }

    #[test]
    fn shows_the_server_and_flags_a_context_mismatch() {
        let status = Status {
            model: "lmstudio/google/gemma".into(),
            context: Some((1638, Some(16384))),
            speed: Some(smith_core::Speed {
                first_token_ms: 800,
                tokens_per_second: Some(23.42),
            }),
            ..Status::default()
        };
        let mut panel = Panel {
            server_for: "lmstudio/google/gemma".into(),
            server: Some(Ok(Server {
                kind: "LM Studio".into(),
                url: "http://localhost:1234".into(),
                models: vec![
                    LoadedModel {
                        id: "other".into(),
                        ..LoadedModel::default()
                    },
                    LoadedModel {
                        id: "google/gemma".into(),
                        size_bytes: Some(6_861_915_950),
                        context: Some(8192),
                        quantization: Some("4bit".into()),
                        unloads_in_secs: Some(3000),
                        ..LoadedModel::default()
                    },
                ],
            })),
            ..Panel::default()
        };
        panel.record(Machine {
            cpu_percent: 12.0,
            memory_used: 12 * 1_073_741_824,
            memory_total: 16 * 1_073_741_824,
            gpu: Some(Gpu {
                busy_percent: 91,
                memory_used: Some(711_753_728),
                memory_total: None,
            }),
        });
        let app = App::new(status.clone());
        let shown = text(&lines(&app, &panel, 33, 60, 0).0);
        let has = |s: &str| shown.iter().any(|l| l.contains(s));
        assert!(has("23.4 tok/s") && has("0.8 s"), "{shown:#?}");
        // The server's context is the real window.
        assert!(has("1.6k / 8.2k  19%"), "{shown:#?}");
        assert!(has("config 16.4k, loaded 8.2k"), "{shown:#?}");
        assert!(has("LM Studio  localhost:1234"));
        let gemma = shown
            .iter()
            .position(|l| l.starts_with("gemma"))
            .expect("gemma");
        let other = shown
            .iter()
            .position(|l| l.starts_with("other"))
            .expect("other");
        assert!(gemma < other, "the current model first: {shown:#?}");
        assert!(has("6.9 GB · 8.2k context") && has("unloads in 50 min"));
        assert!(has(" 12%") && has(" 91%") && has("12 / 16 GB  75%") && has("0.7 GB"));

        // Another model's server isn't shown as this one's.
        panel.server_for = "lmstudio/else".into();
        assert!(
            !text(&lines(&app, &panel, 33, 60, 0).0)
                .iter()
                .any(|l| l.contains("LM Studio"))
        );
    }

    fn saved(id: &str, title: &str, updated: u64) -> SessionInfo {
        SessionInfo {
            id: id.into(),
            workspace: std::path::PathBuf::from("/w"),
            title: title.into(),
            model: "m".into(),
            updated,
            prompts: 1,
        }
    }

    #[test]
    fn the_to_do_list_comes_first_and_folds_when_long() {
        use smith_core::{Todo, TodoStatus};
        let todo = |content: &str, status| Todo {
            content: content.into(),
            status,
        };
        let mut app = App::new(Status::default());
        app.todos = vec![
            todo("read the code", TodoStatus::Completed),
            todo("fix the parser", TodoStatus::InProgress),
            todo("run the tests", TodoStatus::Pending),
        ];
        let (lines, targets) = lines(&app, &Panel::default(), 33, 60, 0);
        let shown = text(&lines);
        assert_eq!(
            &shown[..6],
            [
                "To-do · 1/3 done",
                "✓ read the code",
                "▶ fix the parser",
                "○ run the tests",
                "",
                "Chats"
            ]
        );
        assert_eq!(targets.len(), lines.len());

        // 15 items, 5 finished: those fold into one line, the rest show until the room runs out.
        app.todos = (0..15)
            .map(|i| {
                let status = if i < 5 {
                    TodoStatus::Completed
                } else {
                    TodoStatus::Pending
                };
                todo(&format!("step {i}"), status)
            })
            .collect();
        let shown = text(&lines_of(&app));
        assert_eq!(shown[0], "To-do · 5/15 done");
        assert_eq!(shown[1], "✓ 5 done");
        assert_eq!(shown[2], "○ step 5");
        assert_eq!(shown[9], "○ step 12");
        assert_eq!(shown[10], "… 2 more");
        assert_eq!(shown[11], "");
    }

    fn lines_of(app: &App) -> Vec<Line<'static>> {
        lines(app, &Panel::default(), 33, 60, 0).0
    }

    #[test]
    fn chats_and_saved_conversations_are_clickable() {
        let mut app = App::new(Status::default());
        app.tabs = vec![
            crate::app::Tab {
                name: "chat 1".into(),
                model: "lmstudio/google/gemma".into(),
                ..Default::default()
            },
            crate::app::Tab {
                name: "chat 2".into(),
                busy: true,
                ..Default::default()
            },
        ];
        app.active_tab = 1;
        let now = 1_000_000;
        let panel = Panel {
            recent: vec![
                saved("open", "in a chat", now),
                saved("a", "fix the parser", now - 300),
                saved("b", "old one", now - 3 * 86_400),
            ],
            open: vec!["open".into()],
            ..Panel::default()
        };
        let (lines, targets) = lines(&app, &panel, 33, 60, now);
        let shown = text(&lines);
        assert_eq!(&shown[..3], ["Chats", "1 chat 1  gemma", "2 chat 2 ●  "]);
        assert_eq!(shown[3], "saved · a click opens one");
        assert!(
            shown[4].starts_with("fix the parser") && shown[4].ends_with("5m"),
            "{shown:#?}"
        );
        assert!(shown[5].ends_with("3d"));
        assert!(
            !shown.iter().any(|l| l.contains("in a chat")),
            "open ones aren't listed"
        );
        assert_eq!(
            targets[..6],
            [
                None,
                Some(Target::Chat(0)),
                Some(Target::Chat(1)),
                None,
                Some(Target::Saved("a".into())),
                Some(Target::Saved("b".into())),
            ]
        );
        assert_eq!(lines.len(), targets.len());
        // A short panel lists fewer saved conversations.
        let (short, _) = super::lines(&app, &panel, 33, 12, now);
        assert!(text(&short).iter().all(|l| !l.contains("old one")));
    }

    fn breakdown() -> smith_core::ContextBreakdown {
        use smith_core::{ContextBreakdown, ContextPart, PartKind};
        let part = |kind, tokens| ContextPart {
            kind,
            tokens,
            items: Vec::new(),
        };
        ContextBreakdown {
            window: Some(10_000),
            reported: None,
            calibrated: false,
            parts: vec![
                part(PartKind::SystemPrompt, 1_200),
                part(PartKind::McpTools, 1_500),
                part(PartKind::ToolResults, 3_000),
            ],
            used: 5_700,
            reserved: 1_000,
            compact_at: None,
            deferred: part(PartKind::DeferredTools, 0),
        }
    }

    #[test]
    fn shows_what_fills_the_context_and_a_click_opens_the_page() {
        let mut app = App::new(Status {
            context: Some((5_700, Some(10_000))),
            ..Status::default()
        });
        let panel = Panel::default();
        let none = text(&lines(&app, &panel, 33, 60, 0).0);
        assert!(!none.iter().any(|l| l.contains("System")), "{none:#?}");

        app.context = Some(Box::new(breakdown()));
        let (lines, targets) = lines(&app, &panel, 33, 60, 0);
        let shown = text(&lines);
        let find = |s: &str| shown.iter().position(|l| l.contains(s)).expect(s);
        assert!(shown[find("System")].contains("1.2k") && shown[find("System")].contains("12%"));
        assert!(shown[find("MCP tools")].contains("15%"), "{shown:#?}");
        assert!(shown[find("Results")].contains("30%"));
        assert!(shown[find("Free")].contains("3.3k"));
        // Nothing to show is left out.
        assert!(
            !shown
                .iter()
                .any(|l| l.contains("Images") || l.contains("Skills"))
        );
        // The bar and every row open the page; the model section above does not.
        let bar = shown.iter().position(|l| l.starts_with('[')).expect("bar");
        for target in &targets[bar..=find("Free")] {
            assert_eq!(target, &Some(Target::Context), "{shown:#?}");
        }
        assert_eq!(targets[bar - 1], None);
        assert_eq!(targets[find("Free") + 1], None);
    }

    #[test]
    fn a_narrow_panel_drops_the_percent_and_keeps_to_its_width() {
        let mut app = App::new(Status::default());
        app.context = Some(Box::new(breakdown()));
        let width = 24;
        let shown = text(&lines(&app, &Panel::default(), width, 60, 0).0);
        let row = shown.iter().find(|l| l.contains("MCP tools")).expect("row");
        assert!(row.contains("1.5k") && !row.contains('%'), "{row}");
        assert!(
            shown
                .iter()
                .filter(|l| l.contains("1.") || l.starts_with('['))
                .all(|l| l.chars().count() <= width),
            "{shown:#?}"
        );
    }
}
