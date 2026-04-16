//! Optional TUI for interactive agenda viewing

use crossterm::{
    event::{self, DisableMouseCapture, EnableMouseCapture, Event as CEvent, KeyCode},
    execute,
    terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen},
};
use ratatui::{
    backend::CrosstermBackend,
    layout::{Constraint, Layout},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, List, ListItem, ListState, Paragraph, Wrap},
    Frame, Terminal,
};
use std::io;
use std::time::Duration;

use crate::config;
use crate::db;
use crate::models::Event;

pub fn run_tui() -> Result<(), Box<dyn std::error::Error>> {
    // Setup terminal
    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen, EnableMouseCapture)?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;

    // App state
    let db_path = config::db_path();
    let conn = db::open_db(&db_path)?;
    let mut events = db::get_week_events(&conn)?;
    let mut list_state = ListState::default();
    list_state.select(Some(0));

    // Main loop
    loop {
        terminal.draw(|f| ui(f, &events, &mut list_state))?;

        // Handle input
        if crossterm::event::poll(Duration::from_millis(250))? {
            if let CEvent::Key(key) = event::read()? {
                match key.code {
                    KeyCode::Char('q') | KeyCode::Esc => break,
                    KeyCode::Down => {
                        let selected = list_state.selected().unwrap_or(0);
                        if selected < events.len().saturating_sub(1) {
                            list_state.select(Some(selected + 1));
                        }
                    }
                    KeyCode::Up => {
                        let selected = list_state.selected().unwrap_or(0);
                        if selected > 0 {
                            list_state.select(Some(selected - 1));
                        }
                    }
                    KeyCode::Char('r') => {
                        // Refresh events from DB
                        match db::get_week_events(&conn) {
                            Ok(new_events) => {
                                events = new_events;
                                // Keep selection in bounds
                                if list_state.selected().unwrap_or(0) >= events.len() {
                                    list_state.select(Some(events.len().saturating_sub(1)));
                                }
                            }
                            Err(_) => {} // Keep current events on error
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    // Restore terminal
    disable_raw_mode()?;
    execute!(
        terminal.backend_mut(),
        LeaveAlternateScreen,
        DisableMouseCapture
    )?;
    terminal.show_cursor()?;

    Ok(())
}

fn ui(
    f: &mut Frame,
    events: &[Event],
    list_state: &mut ListState,
) {
    let size = f.area();

    // Layout: header + event list + detail pane
    let chunks = Layout::default()
        .constraints([
            Constraint::Length(3),  // Header
            Constraint::Min(5),    // Event list
            Constraint::Length(7), // Detail pane
        ])
        .split(size);

    // Header
    let title = Paragraph::new(Line::from(vec![
        Span::styled(
            " 📅 CalD ",
            Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            "Agenda",
            Style::default().fg(Color::White),
        ),
        Span::styled(
            "  [q]uit  [↑↓]nav  [r]efresh ",
            Style::default().fg(Color::DarkGray),
        ),
    ]))
    .block(Block::default().borders(Borders::BOTTOM).style(Style::default().fg(Color::DarkGray)));
    f.render_widget(title, chunks[0]);

    // Event list
    let items: Vec<ListItem> = events
        .iter()
        .map(|evt| {
            let marker = if evt.is_now() {
                "🔴"
            } else if evt.is_past() {
                "⬜"
            } else if evt.all_day {
                "📅"
            } else {
                "🟢"
            };

            let time_str = if evt.all_day {
                evt.start_local().format("%b %d").to_string()
            } else {
                evt.start_local().format("%b %d %H:%M").to_string()
            };

            let style = if evt.is_past() {
                Style::default().fg(Color::DarkGray)
            } else if evt.is_now() {
                Style::default().fg(Color::Yellow).add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(Color::White)
            };

            ListItem::new(Line::from(vec![
                Span::styled(format!("{} ", marker), Style::default()),
                Span::styled(format!("{:12} ", time_str), Style::default().fg(Color::Cyan)),
                Span::styled(evt.summary.clone(), style),
            ]))
        })
        .collect();

    let list = List::new(items)
        .block(
            Block::default()
                .borders(Borders::NONE)
                .title("Events this week"),
        )
        .highlight_style(
            Style::default()
                .bg(Color::DarkGray)
                .add_modifier(Modifier::BOLD),
        )
        .highlight_symbol("▶ ");
    f.render_stateful_widget(list, chunks[1], list_state);

    // Detail pane
    let selected_idx = list_state.selected().unwrap_or(0);
    let detail_text = if let Some(evt) = events.get(selected_idx) {
        let mut lines = vec![
            Line::from(vec![
                Span::styled("Summary: ", Style::default().fg(Color::Cyan)),
                Span::raw(&evt.summary),
            ]),
            Line::from(vec![
                Span::styled("Time:     ", Style::default().fg(Color::Cyan)),
                Span::raw(evt.format_time_range()),
            ]),
        ];
        if let Some(loc) = &evt.location {
            lines.push(Line::from(vec![
                Span::styled("Location: ", Style::default().fg(Color::Cyan)),
                Span::raw(loc),
            ]));
        }
        if let Some(desc) = &evt.description {
            lines.push(Line::from(vec![
                Span::styled("Details:  ", Style::default().fg(Color::Cyan)),
                Span::raw(desc),
            ]));
        }
        lines
    } else {
        vec![Line::from(Span::styled(
            "No event selected",
            Style::default().fg(Color::DarkGray),
        ))]
    };

    let detail = Paragraph::new(detail_text)
        .block(
            Block::default()
                .borders(Borders::TOP)
                .style(Style::default().fg(Color::DarkGray)),
        )
        .wrap(Wrap { trim: true });
    f.render_widget(detail, chunks[2]);
}
