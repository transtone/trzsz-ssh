//! Host picker: a small `ratatui` list shown when no destination was given.
//!
//! Only the essentials so far (Go `prompt.go` + `internal/table` is far bigger):
//! filter by typing, `Up`/`Down`, `Enter` to connect, `Esc` to quit.

use ratatui::backend::CrosstermBackend;
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use ratatui::crossterm::execute;
use ratatui::crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Paragraph};
use ratatui::{Frame, Terminal};

/// Filter + selection state, kept free of terminal code so it can be tested.
#[derive(Debug, Default)]
pub struct PickerState {
    hosts: Vec<String>,
    query: String,
    selected: usize,
}

impl PickerState {
    pub fn new(hosts: Vec<String>) -> Self {
        Self {
            hosts,
            query: String::new(),
            selected: 0,
        }
    }

    pub fn query(&self) -> &str {
        &self.query
    }

    /// Hosts matching the query (case-insensitive substring).
    pub fn visible(&self) -> Vec<&str> {
        if self.query.is_empty() {
            return self.hosts.iter().map(String::as_str).collect();
        }
        let needle = self.query.to_lowercase();
        self.hosts
            .iter()
            .filter(|host| host.to_lowercase().contains(&needle))
            .map(String::as_str)
            .collect()
    }

    pub fn selected_index(&self) -> usize {
        self.selected
    }

    pub fn selected_host(&self) -> Option<String> {
        self.visible()
            .get(self.selected)
            .map(|host| host.to_string())
    }

    fn push(&mut self, ch: char) {
        self.query.push(ch);
        self.selected = 0;
    }

    fn backspace(&mut self) {
        self.query.pop();
        self.selected = 0;
    }

    fn move_by(&mut self, delta: isize) {
        let len = self.visible().len();
        if len == 0 {
            self.selected = 0;
            return;
        }
        let next = self.selected as isize + delta;
        self.selected = next.clamp(0, len as isize - 1) as usize;
    }
}

/// What the picker returned.
#[derive(Debug, PartialEq, Eq)]
pub enum Choice {
    Host(String),
    Cancelled,
}

/// Run the picker. Falls back to `Cancelled` when there is nothing to show.
pub fn pick(hosts: Vec<String>) -> anyhow::Result<Choice> {
    if hosts.is_empty() {
        return Ok(Choice::Cancelled);
    }

    enable_raw_mode()?;
    let mut stdout = std::io::stdout();
    execute!(stdout, EnterAlternateScreen)?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;
    terminal.clear()?;

    let mut state = PickerState::new(hosts);
    let outcome = event_loop(&mut terminal, &mut state);

    disable_raw_mode()?;
    execute!(terminal.backend_mut(), LeaveAlternateScreen)?;
    terminal.show_cursor()?;

    outcome
}

fn event_loop(
    terminal: &mut Terminal<CrosstermBackend<std::io::Stdout>>,
    state: &mut PickerState,
) -> anyhow::Result<Choice> {
    loop {
        terminal.draw(|frame| draw(frame, state))?;
        let Event::Key(key) = event::read()? else {
            continue;
        };
        if key.kind != KeyEventKind::Press {
            continue;
        }
        match key.code {
            KeyCode::Esc => return Ok(Choice::Cancelled),
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                return Ok(Choice::Cancelled);
            }
            KeyCode::Enter => {
                if let Some(host) = state.selected_host() {
                    return Ok(Choice::Host(host));
                }
            }
            KeyCode::Up => state.move_by(-1),
            KeyCode::Down => state.move_by(1),
            KeyCode::PageUp => state.move_by(-10),
            KeyCode::PageDown => state.move_by(10),
            KeyCode::Backspace => state.backspace(),
            KeyCode::Char(ch) => state.push(ch),
            _ => {}
        }
    }
}

fn draw(frame: &mut Frame, state: &PickerState) {
    let [header, list, footer] = Layout::vertical([
        Constraint::Length(3),
        Constraint::Min(1),
        Constraint::Length(2),
    ])
    .areas(frame.area());

    let prompt = if state.query().is_empty() {
        "type to search".to_string()
    } else {
        state.query().to_string()
    };
    let search = Paragraph::new(prompt).block(Block::bordered().title(" tssh "));
    frame.render_widget(search, header);

    let selected = state.selected_index();
    let mut lines = Vec::new();
    for (index, host) in state.visible().iter().enumerate() {
        let style = if index == selected {
            Style::default()
                .fg(Color::Black)
                .bg(Color::Cyan)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default()
        };
        lines.push(Line::from(Span::styled(format!(" {host}"), style)));
    }
    let visible = state.visible().len();
    let title = format!(" {visible} host(s) ");
    frame.render_widget(
        Paragraph::new(lines).block(Block::bordered().title(title)),
        list,
    );

    let help = Paragraph::new(" ↑/↓ move   Enter connect   Esc quit ")
        .style(Style::default().fg(Color::DarkGray));
    frame.render_widget(help, shrink(footer));
}

fn shrink(area: Rect) -> Rect {
    Rect {
        x: area.x,
        y: area.y,
        width: area.width,
        height: area.height.min(1),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state() -> PickerState {
        PickerState::new(vec![
            "alpha".into(),
            "beta".into(),
            "gamma".into(),
            "delta".into(),
        ])
    }

    #[test]
    fn filters_case_insensitively() {
        let mut state = state();
        state.push('L');
        state.push('T');
        assert_eq!(state.visible(), vec!["delta"]);
        assert_eq!(state.selected_host().as_deref(), Some("delta"));
    }

    #[test]
    fn backspace_restores_everything() {
        let mut state = state();
        state.push('z');
        assert!(state.visible().is_empty());
        state.backspace();
        assert_eq!(state.visible().len(), 4);
    }

    #[test]
    fn selection_clamps_at_both_ends() {
        let mut state = state();
        state.move_by(-1);
        assert_eq!(state.selected_index(), 0);
        state.move_by(100);
        assert_eq!(state.selected_index(), 3);
        assert_eq!(state.selected_host().as_deref(), Some("delta"));
    }

    #[test]
    fn selection_resets_when_the_query_changes() {
        let mut state = state();
        state.move_by(2);
        assert_eq!(state.selected_index(), 2);
        state.push('m');
        assert_eq!(state.selected_index(), 0);
        assert_eq!(state.selected_host().as_deref(), Some("gamma"));
    }

    #[test]
    fn empty_match_selects_nothing() {
        let mut state = state();
        state.push('q');
        assert_eq!(state.selected_host(), None);
        state.move_by(1);
        assert_eq!(state.selected_index(), 0);
    }
}
