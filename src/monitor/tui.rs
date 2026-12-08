//! The interactive dashboard (ratatui): redraws every `interval` seconds or on a key; q/Q/Esc quit, l/L toggles the
//! full-screen log, Ctrl-C exits 130.

use super::{Shared, Targets, frame_lines, snapshot_for_tui};
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

fn style(st: Option<&str>) -> Style {
    match st {
        Some("title") => Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD),
        Some("ok") => Style::new().fg(Color::Green),
        Some("warn") => Style::new().fg(Color::Yellow),
        Some("bad") => Style::new().fg(Color::Red),
        Some("dim") => Style::new().add_modifier(Modifier::DIM),
        _ => Style::new(),
    }
}

enum Key {
    Quit,
    Interrupt,
    ToggleLog,
    Other,
    Timeout,
}

/// Wait up to `interval` for a key, checking for an external SIGINT every 100 ms.
fn wait_key(interval: f64) -> Key {
    let deadline = Instant::now() + Duration::from_secs_f64(interval.min(86400.0));
    loop {
        if crate::SIGINT_SEEN.load(Ordering::SeqCst) != 0 {
            return Key::Interrupt;
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Key::Timeout;
        }
        match event::poll(left.min(Duration::from_millis(100))) {
            Ok(true) => match event::read() {
                Ok(Event::Key(k)) if k.kind == KeyEventKind::Press => {
                    return match k.code {
                        KeyCode::Char('c') if k.modifiers.contains(KeyModifiers::CONTROL) => {
                            Key::Interrupt
                        }
                        KeyCode::Char('q' | 'Q') | KeyCode::Esc => Key::Quit,
                        KeyCode::Char('l' | 'L') => Key::ToggleLog,
                        _ => Key::Other,
                    };
                }
                Ok(Event::Resize(..)) => return Key::Other,
                Ok(_) => {}
                Err(_) => return Key::Timeout,
            },
            Ok(false) => {}
            Err(_) => return Key::Timeout,
        }
    }
}

pub fn run(j: &Shared, t: &Targets, interval: f64) -> i32 {
    crate::SIGINT_DEFER.store(1, Ordering::SeqCst);
    let mut term = match ratatui::try_init() {
        Ok(term) => term,
        Err(e) => crate::crash("_curses.error", &format!("setupterm: {e}")),
    };
    let mut big_log = false;
    let code = loop {
        let s = snapshot_for_tui(j, t);
        let drawn = term.draw(|f| {
            let area = f.area();
            let lines: Vec<Line> = frame_lines(
                &s,
                area.width as usize,
                area.height as usize,
                big_log,
                &t.ports,
            )
            .into_iter()
            .take(area.height as usize)
            .map(|(text, st)| Line::from(Span::styled(text, style(st))))
            .collect();
            f.render_widget(Paragraph::new(lines), area);
        });
        if drawn.is_err() {
            break 1;
        }
        match wait_key(interval) {
            Key::Quit => break 0,
            Key::Interrupt => break 130,
            Key::ToggleLog => big_log = !big_log,
            Key::Other | Key::Timeout => {}
        }
    };
    ratatui::restore();
    code
}
