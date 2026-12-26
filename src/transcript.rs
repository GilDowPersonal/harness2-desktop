use crate::{
    Action,
    desktop::{Desktop, EXAMPLES},
    history::*,
    view::*,
};
use harness2_desktop::engine::Diagram;
use objc2_app_kit::*;
use objc2_foundation::*;

pub fn formatted(text: &str, size: f64) -> R<NSMutableAttributedString> {
    let out = attributed("", size, REG, INK);
    let mut code = false;
    for line in text.lines() {
        if line.trim_start().starts_with("```") {
            code = !code;
            continue;
        }
        if !code && line.trim().is_empty() {
            continue;
        }
        if out.length() != 0 {
            out.appendAttributedString(&attributed("\n", size, REG, INK))
        }
        if code || line.starts_with('|') {
            let mono = attributed(line, size - 2., REG, 0x32335d);
            // SAFETY: Valid UTF-16 range and AppKit font object.
            unsafe {
                mono.addAttribute_value_range(
                    NSFontAttributeName,
                    &NSFont::monospacedSystemFontOfSize_weight(size - 2., REG),
                    NSRange::new(0, mono.length()),
                )
            }
            out.appendAttributedString(&mono);
            continue;
        }
        let heading = line.starts_with("# ") || line.starts_with("## ") || line.starts_with("### ");
        let sz = if heading {
            if out.length() == 0 {
                size + 8.
            } else {
                size + 3.
            }
        } else {
            size
        };
        let line = if heading {
            line.trim_start_matches('#').trim_start()
        } else {
            line
        };
        let line = if line.starts_with("- ") || line.starts_with("* ") {
            format!("•  {}", &line[2..])
        } else {
            line.to_string()
        };
        for (i, chunk) in line.split("**").enumerate() {
            for (j, inline) in chunk.split('`').enumerate() {
                let weight = if heading || i % 2 == 1 { BOLD } else { REG };
                let s = attributed(inline, sz, weight, if j % 2 == 1 { 0x4a4098 } else { INK });
                if j % 2 == 1 {
                    // SAFETY: Attribute range is measured using the attributed string itself.
                    unsafe {
                        s.addAttribute_value_range(
                            NSFontAttributeName,
                            &NSFont::monospacedSystemFontOfSize_weight(sz - 1.5, REG),
                            NSRange::new(0, s.length()),
                        )
                    }
                }
                out.appendAttributedString(&s);
            }
        }
    }
    let paragraph = NSMutableParagraphStyle::new();
    paragraph.setLineSpacing(3.5);
    paragraph.setParagraphSpacing(9.);
    // SAFETY: Standard paragraph attribute with full UTF-16 range.
    unsafe {
        out.addAttribute_value_range(
            NSParagraphStyleAttributeName,
            &paragraph,
            NSRange::new(0, out.length()),
        )
    }
    out
}
fn diagram(parent: &NSView, d: &Diagram, x: f64, mut y: f64, w: f64) -> f64 {
    y += rich(parent, x, y, w, &attributed(&d.title, 23., BOLD, INK)) + 12.;
    y += rich(parent, x, y, w, &formatted(&d.summary, 16.)) + 21.;
    let colors = [0xccc9ff, 0xb9edcf, 0xffdf9c, 0xf9c3ce, 0xb9daff, 0xedd1ff];
    let sum = d.steps.iter().filter_map(|s| s.value).sum::<f64>();
    let chart = sum > 0. && d.steps.iter().all(|s| s.value.is_some_and(|v| v >= 0.));
    if chart {
        let bar = panel(parent, rect(x, y, w, 38.), LIGHT, 10., None);
        if let Some(layer) = bar.layer() {
            layer.setMasksToBounds(true)
        }
        let mut offset = 0.;
        for (i, s) in d.steps.iter().enumerate() {
            let v = s.value.unwrap_or(0.);
            let dx = w * v / sum;
            if dx >= 1. {
                let block = panel(
                    &bar,
                    rect(offset, 0., dx + 0.5, 38.),
                    colors[i % colors.len()],
                    0.,
                    None,
                );
                let t = format!("{v} {}", d.unit);
                hint(&block, &t);
                if dx >= (t.chars().count() * 7 + 11) as f64 {
                    center(&label(&block, rect(0., 9., dx, 23.), &t, 14., BOLD, INK))
                }
            }
            offset += dx;
        }
        y += 64.;
    }
    for (i, s) in d.steps.iter().enumerate() {
        let base = y;
        let n = panel(
            parent,
            rect(x, y, 26., 26.),
            colors[i % colors.len()],
            13.,
            None,
        );
        center(&label(
            &n,
            rect(0., 4., 26., 19.),
            &(i + 1).to_string(),
            13.,
            BOLD,
            INK,
        ));
        let prefix = s
            .value
            .map(|v| format!("{v} {}    ", d.unit))
            .unwrap_or_default();
        let title = attributed(
            &prefix,
            16.,
            BOLD,
            [ACCENT, GREEN, 0xa85e00, 0xb12b54][i % 4],
        );
        title.appendAttributedString(&attributed(&s.title, 16., BOLD, INK));
        y += rich(parent, x + 40., y + 2., w - 40., &title) + 6.;
        y += wrap(
            parent,
            rect(x + 40., y, w - 40., 24.),
            &s.detail,
            15.,
            0x424554,
        ) + 19.;
        if i + 1 < d.steps.len() {
            rule(parent, rect(x + 13., base + 26., 1., y - base - 26.))
        }
    }
    y
}
fn show_turn(parent: &NSView, t: &Turn, n: usize, active: bool, x: f64, mut y: f64, w: f64) -> f64 {
    let q = &t.req.prompt;
    let max_width = w * 0.86;
    let measure = NSTextField::labelWithString(&ns(q), mtm());
    measure.setFont(Some(&font(16., REG)));
    measure.sizeToFit();
    let width = (measure.frame().size.width + 36.).min(max_width).max(75.);
    let bubble = panel(
        parent,
        rect(x + w - width, y, width, 40.),
        0xeff0f5,
        17.,
        None,
    );
    let h = wrap(&bubble, rect(16., 12., width - 32., 20.), q, 16., INK) + 24.;
    bubble.setFrameSize(NSSize::new(width, h));
    y += h + 33.;
    symbol(
        parent,
        rect(x, y - 3., 30., 30.),
        "square.3.layers.3d",
        22.,
        ACCENT,
    );
    label(
        parent,
        rect(x + 38., y, 90., 25.),
        "Harness²",
        16.,
        0.42,
        INK,
    );
    let provider = name(&t.req.provider);
    let px = provider.chars().count() as f64 * 7. + 21.;
    let chip = panel(
        parent,
        rect(x + 126., y - 1., px, 24.),
        0xf7f8fb,
        12.,
        Some(RULE),
    );
    center(&label(
        &chip,
        rect(0., 4., px, 18.),
        provider,
        12.,
        REG,
        MUTED,
    ));
    hint(
        &chip,
        if t.req.model.is_empty() {
            "Provider default"
        } else {
            &t.req.model
        },
    );
    let run = button(
        parent,
        rect(x + w - 93., y - 3., 93., 28.),
        Action::SelectRun(n),
        name(&t.req.mode),
        symbol_for(&t.req.mode),
        12.,
        if active { ACCENT } else { MUTED },
    );
    if active {
        style(&run, 0xf4f3ff, 9., None)
    }
    hint(&run, "Show this run in the graph");
    y += 44.;
    if t.status == "running" {
        let latest = t
            .stages
            .iter()
            .rev()
            .find(|v| v.s.phase == "answer" && v.s.status == "done" && !v.s.text.is_empty());
        symbol(parent, rect(x, y, 20., 21.), "ellipsis.circle", 15., ACCENT);
        label(
            parent,
            rect(x + 27., y, w - 33., 23.),
            &t.progress(),
            14.,
            MED,
            MUTED,
        );
        y += 35.;
        if !t.answer.is_empty() {
            y += rich(parent, x, y, w, &formatted(&t.answer, 16.))
        } else if let Some(v) = latest {
            label(
                parent,
                rect(x, y, w, 21.),
                &format!("{}  ·  Preview", stage_name(&v.s.id)),
                12.,
                MED,
                ACCENT,
            );
            y += 26.;
            y += rich(parent, x, y, w, &formatted(&v.s.text, 15.));
        }
        return y + 6.;
    }
    if t.status != "done" {
        y += wrap(
            parent,
            rect(x, y, w, 22.),
            &t.error,
            14.,
            if t.status == "stopped" { MUTED } else { RED },
        ) + 13.;
        outline(
            parent,
            rect(x, y, 103., 32.),
            Action::Retry(n),
            "Retry",
            "arrow.clockwise",
        );
        if t.req.provider == "chatgpt" {
            button(
                parent,
                rect(x + 110., y, 170., 32.),
                Action::Usage,
                "Manage usage",
                "arrow.up.right",
                13.,
                ACCENT,
            );
        }
        if !t.answer.is_empty() {
            y += rich(parent, x, y + 45., w, &formatted(&t.answer, 15.)) + 16.;
        }
        return y + 44.;
    }
    if let Some(d) = &t.diagram {
        y = diagram(parent, d, x, y, w)
    } else {
        y += rich(parent, x, y, w, &formatted(&t.answer, 16.)) + 17.;
    }
    let mut dx = x - 6.;
    for (index, title, img) in [
        (0, "Copy", "doc.on.doc"),
        (1, "Refine", "slider.horizontal.3"),
        (2, "Explain", "questionmark.circle"),
        (3, "Visualize", "photo"),
    ] {
        let width = if w < 430. {
            (w / 4.).floor()
        } else {
            [76., 89., 94., 102.][index]
        };
        let a = if index == 0 {
            Action::Copy(n)
        } else {
            Action::Follow(n, index)
        };
        let b = button(
            parent,
            rect(dx, y, width, 32.),
            a,
            title,
            img,
            if w < 393. { 12. } else { 13.5 },
            0x494d5b,
        );
        hint(
            &b,
            [
                "Copy this answer",
                "Refine this answer with multiple model calls",
                "Explain this answer",
                "Visualize this answer",
            ][index],
        );
        dx += width + if w < 430. { 0. } else { (w * 0.02).min(20.) };
    }
    y + 37.
}
impl Desktop {
    pub fn conversation(&self, only_latest: bool) {
        let previous = self.scroll.documentVisibleRect();
        let was_bottom =
            self.thread.frame().size.height - previous.origin.y - previous.size.height < 70.;
        let size = self.scroll.contentSize();
        let w = size.width;
        let x = ((w - 865.) / 2.).max(if w < 520. { 18. } else { 27. });
        let mut y = 29.;
        if let Some(c) = self.chat().filter(|c| !c.turns.is_empty()) {
            // Streaming changes only the newest turn. Preserve the other text views and selections.
            let rows = self.thread.subviews();
            let first = if only_latest
                && rows.count() == c.turns.len()
                && let Some(last) = rows.lastObject()
            {
                y = last.frame().origin.y;
                last.removeFromSuperview();
                c.turns.len() - 1
            } else {
                clear(&self.thread);
                0
            };
            for (n, t) in c.turns.iter().enumerate().skip(first) {
                let row = Surface::make(rect(0., y, w, 1.));
                let top = if n > 0 {
                    rule(&row, rect(x, 24., w - 2. * x, 1.));
                    51.
                } else {
                    0.
                };
                let h = show_turn(&row, t, n, n == self.turn, x, top, w - 2. * x).ceil();
                row.setFrameSize(NSSize::new(w, h));
                self.thread.addSubview(&row);
                y += h;
            }
            y += 23.;
        } else {
            clear(&self.thread);
            let compact = size.height < 440.;
            y = ((size.height - if compact { 248. } else { 301. }) / 2.).max(20.);
            symbol(
                &self.thread,
                rect(w / 2. - 33., y, 66., 56.),
                "square.3.layers.3d",
                42.,
                ACCENT,
            );
            y += if compact { 62. } else { 74. };
            let title = if w < 500. {
                22.
            } else if w < 580. {
                25.
            } else {
                29.
            };
            center(&label(
                &self.thread,
                rect(7., y, w - 14., 39.),
                "What would you like to work on?",
                title,
                0.36,
                INK,
            ));
            y += 42.;
            center(&label(
                &self.thread,
                rect(8., y, w - 16., 23.),
                "Ask a question or try one of these starting points.",
                if w < 490. { 13. } else { 15. },
                REG,
                MUTED,
            ));
            y += if compact { 34. } else { 50. };
            let card_w = (w - 48.).min(339.);
            for (i, (title, mode, _)) in EXAMPLES.iter().enumerate() {
                let b = outline(
                    &self.thread,
                    rect(
                        (w - card_w) / 2.,
                        y,
                        card_w,
                        if compact { 38. } else { 46. },
                    ),
                    Action::Example(i),
                    title,
                    symbol_for(MODES[*mode]),
                );
                b.setContentTintColor(Some(&rgb(ACCENT)));
                hint(
                    &b,
                    "Place an example in the composer to edit before sending",
                );
                y += if compact { 46. } else { 56. };
            }
            y += 14.;
        }
        self.thread.setFrameSize(NSSize::new(w, y.max(size.height)));
        if self.selected.is_none() {
            scroll_y(&self.scroll, 0.)
        } else if was_bottom {
            self.bottom()
        } else {
            scroll_y(&self.scroll, previous.origin.y)
        }
    }
    pub fn bottom(&self) {
        scroll_y(
            &self.scroll,
            self.thread.frame().size.height - self.scroll.contentSize().height,
        );
        self.update_jump();
    }
    pub fn update_jump(&self) {
        let visible = self.scroll.documentVisibleRect();
        let gap = self.thread.frame().size.height - visible.origin.y - visible.size.height;
        let hidden = self.selected.is_none() || gap < 75.;
        if hidden != self.jump.isHidden() {
            self.jump.setHidden(hidden)
        }
    }
}
