// SPDX-License-Identifier: AGPL-3.0-or-later
//! The terminal interface of plektaro: everything with the keyboard, and with the mouse – a click does what the key or
//! the row under it does, the wheel moves like the arrow keys; `m` hands the mouse back to the terminal (to select
//! text). It shows the repositories of a workspace – OPEN: what is in them. It works through the workspace of
//! `plektaro-service` only, like every other interface. Its colours are the design tokens' ([`theme`]).

pub mod brand;
mod theme;

pub use theme::{ColorMode, Theme};

use ratatui::{
    Frame,
    crossterm::{
        event::{
            self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEvent, KeyEventKind, MouseButton,
            MouseEvent, MouseEventKind,
        },
        execute,
    },
    layout::{Constraint, Layout, Position, Rect},
    text::{Line, Span},
    widgets::{Block, List, ListItem, ListState, Paragraph},
};

use plektaro_core::Repo;
use plektaro_service::Workspace;

/// Why the interface ended with an error.
#[derive(Debug, thiserror::Error)]
pub enum TuiError {
    /// The terminal.
    #[error("terminal: {0}")]
    Terminal(#[from] std::io::Error),
}

/// The actions at the bottom, each with its key – clickable as well.
const ACTIONS: [(char, &str); 3] = [('r', "reload"), ('m', "mouse"), ('q', "quit")];

/// The state of the interface; drawing it is [`draw`], changing it [`App::key`] and [`App::mouse`].
#[derive(Debug)]
pub struct App<'a> {
    workspace: &'a Workspace,
    /// The repositories, as they were read last.
    repos: Vec<Repo>,
    selected: Option<usize>,
    message: String,
    /// Whether the interface has the mouse.
    pub mouse: bool,
    /// Whether to end.
    pub quit: bool,
    /// Where the last frame put the list and the actions, for clicks.
    list: Rect,
    actions: Vec<(Rect, char)>,
    /// The styles, from the design tokens.
    theme: Theme,
}

impl<'a> App<'a> {
    /// The interface on a workspace.
    pub fn new(workspace: &'a Workspace) -> Self {
        let mut app = App {
            workspace,
            repos: Vec::new(),
            selected: None,
            message: String::new(),
            mouse: true,
            quit: false,
            list: Rect::default(),
            actions: Vec::new(),
            theme: Theme::detect(),
        };
        app.reload();
        app
    }

    /// Reads the repositories again; the selection stays on the same one, if it is still there.
    fn reload(&mut self) {
        let before = self.selected.and_then(|at| self.repos.get(at)).cloned();
        match self.workspace.git().and_then(|git| git.repos()) {
            Ok(repos) => {
                self.message = match repos.len() {
                    1 => "1 repository".into(),
                    n => format!("{n} repositories"),
                };
                self.repos = repos;
            }
            Err(error) => {
                self.message = error.to_string();
                self.repos.clear();
            }
        }
        let same = before.and_then(|repo| self.repos.iter().position(|r| *r == repo));
        self.selected = same.or((!self.repos.is_empty()).then_some(0));
    }

    /// Handles a key.
    pub fn key(&mut self, key: KeyEvent) {
        let count = self.repos.len();
        match key.code {
            KeyCode::Char('q') | KeyCode::Esc => self.quit = true,
            KeyCode::Char('r') => self.reload(),
            KeyCode::Char('m') => self.mouse = !self.mouse,
            KeyCode::Down if count > 0 => self.selected = Some(self.selected.map_or(0, |s| (s + 1).min(count - 1))),
            KeyCode::Up if count > 0 => self.selected = Some(self.selected.map_or(0, |s| s.saturating_sub(1))),
            _ => {}
        }
    }

    /// Handles the mouse.
    pub fn mouse(&mut self, event: MouseEvent) {
        let at = Position::new(event.column, event.row);
        match event.kind {
            MouseEventKind::ScrollDown => self.key(KeyCode::Down.into()),
            MouseEventKind::ScrollUp => self.key(KeyCode::Up.into()),
            MouseEventKind::Down(MouseButton::Left) => {
                if let Some(&(_, key)) = self.actions.iter().find(|(area, _)| area.contains(at)) {
                    self.key(KeyCode::Char(key).into());
                } else if self.list.contains(at) {
                    let row = usize::from(at.y - self.list.y).checked_sub(1);
                    if let Some(row) = row.filter(|row| *row < self.repos.len()) {
                        self.selected = Some(row);
                    }
                }
            }
            _ => {}
        }
    }
}

/// Draws the interface and remembers where the clickable parts are.
pub fn draw(frame: &mut Frame, app: &mut App) {
    let [list, message, bar] =
        Layout::vertical([Constraint::Min(3), Constraint::Length(3), Constraint::Length(1)]).areas(frame.area());
    let rows: Vec<ListItem> =
        app.repos.iter().map(|repo| ListItem::new(format!("{}/{}", repo.owner, repo.name))).collect();
    let mut state = ListState::default().with_selected(app.selected);
    let theme = app.theme;
    let highlight = theme.selected();
    frame.render_stateful_widget(
        List::new(rows)
            .block(Block::bordered().border_style(theme.border()).title(Line::styled(" plektaro ", theme.title())))
            .highlight_style(highlight),
        list,
        &mut state,
    );
    app.list = list;
    let text = Paragraph::new(app.message.as_str()).block(Block::bordered().border_style(theme.border()));
    frame.render_widget(text, message);
    app.actions.clear();
    let mut spans = Vec::new();
    let mut x = bar.x;
    for (key, label) in ACTIONS {
        let label = if key == 'm' && !app.mouse { "mouse off" } else { label };
        let text = format!(" {key} {label} ");
        let width = text.chars().count() as u16;
        app.actions.push((Rect::new(x, bar.y, width, 1), key));
        spans.push(Span::styled(text, highlight));
        spans.push(Span::raw(" "));
        x += width + 1;
    }
    frame.render_widget(Line::from(spans), bar);
}

/// Runs the terminal interface on a workspace until it is left.
pub fn run(workspace: &Workspace) -> Result<(), TuiError> {
    let mut app = App::new(workspace);
    let mut terminal = ratatui::try_init()?;
    let mut mouse = false;
    let result = (|| -> Result<(), TuiError> {
        while !app.quit {
            if app.mouse != mouse {
                mouse = app.mouse;
                if mouse {
                    execute!(std::io::stdout(), EnableMouseCapture)?;
                } else {
                    execute!(std::io::stdout(), DisableMouseCapture)?;
                }
            }
            terminal.draw(|frame| draw(frame, &mut app))?;
            match event::read()? {
                Event::Key(key) if key.kind == KeyEventKind::Press => app.key(key),
                Event::Mouse(event) if app.mouse => app.mouse(event),
                _ => {}
            }
        }
        Ok(())
    })();
    if mouse {
        let _ = execute!(std::io::stdout(), DisableMouseCapture);
    }
    ratatui::restore();
    result
}

#[cfg(test)]
mod tests {
    use ratatui::{Terminal, backend::TestBackend, crossterm::event::KeyModifiers};

    use super::*;

    fn click(column: u16, row: u16) -> MouseEvent {
        MouseEvent { kind: MouseEventKind::Down(MouseButton::Left), column, row, modifiers: KeyModifiers::NONE }
    }

    #[test]
    fn keys_and_clicks_do_the_same() {
        let folder = std::env::temp_dir().join(format!("plektaro-tui-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        let workspace = Workspace::open(&folder).unwrap();
        let mut app = App::new(&workspace);
        assert_eq!((app.selected, app.message.as_str()), (None, "0 repositories"));
        // What the list reads: a folder `<owner>/<name>.git`.
        for repo in ["ada/notes.git", "lin/maps.git"] {
            std::fs::create_dir_all(folder.join(repo)).unwrap();
        }
        let mut terminal = Terminal::new(TestBackend::new(40, 12)).unwrap();
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        // Click "r reload".
        app.mouse(click(1, 11));
        assert_eq!((app.selected, app.message.as_str()), (Some(0), "2 repositories"));
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        let row: String = (1..10).map(|x| terminal.backend().buffer()[(x, 1)].symbol()).collect();
        assert_eq!(row, "ada/notes");
        app.key(KeyCode::Down.into());
        assert_eq!(app.selected, Some(1));
        app.key(KeyCode::Char('r').into());
        assert_eq!(app.selected, Some(1), "the selection stays");
        app.mouse(click(3, 1));
        assert_eq!(app.selected, Some(0));
        app.mouse(click(39, 11));
        assert!(!app.quit, "nothing there");
        app.mouse(click(21, 11));
        assert!(app.quit, "q quit");
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn without_a_folder_it_says_so() {
        let workspace = Workspace::new();
        let app = App::new(&workspace);
        assert!(app.repos.is_empty());
        assert_eq!(app.message, "this workspace has no folder for repositories");
    }
}
