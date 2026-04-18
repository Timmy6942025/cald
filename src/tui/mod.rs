//! Optional TUI for interactive agenda viewing

use crossterm::{
    event::{
        self, DisableMouseCapture, EnableMouseCapture, Event as CEvent, KeyCode, KeyEvent,
        MouseEvent, MouseEventKind,
    },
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

/// Number of events to scroll per PageUp/PageDown
const PAGE_SIZE: usize = 10;

/// Number of days to look ahead for the "Upcoming" view
const UPCOMING_DAYS: i64 = 30;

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

    // View mode: 0 = week, 1 = today, 2 = upcoming (30 days)
    let mut view_mode: u8 = 0;
    // Flag to indicate whether events need to be reloaded from DB
    let mut needs_reload = false;

    // Main loop
    loop {
        terminal.draw(|f| ui(f, &events, &mut list_state, view_mode))?;

        // Handle input
        if crossterm::event::poll(Duration::from_millis(250))? {
            match event::read()? {
                CEvent::Key(key) => {
                    let result = handle_key(
                        key,
                        &events,
                        &mut list_state,
                        &mut view_mode,
                        &mut needs_reload,
                    );
                    if result.is_none() {
                        break;
                    }
                    // result is Some(Some(usize)) or Some(None)
                    if let Some(idx) = result.flatten() {
                        list_state.select(Some(idx));
                    }
                    // Reload events if flag was set
                    if needs_reload {
                        reload_events(&conn, &mut events, &mut list_state, view_mode);
                        needs_reload = false;
                    }
                }
                CEvent::Mouse(mouse) => {
                    handle_mouse(mouse, &events, &mut list_state);
                }
                _ => {}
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

/// Handle a key event. Returns None to quit, Some(idx) for the new selection.
/// Sets `needs_reload` to true when the event list should be refreshed from DB.
fn handle_key(
    key: KeyEvent,
    events: &[Event],
    list_state: &mut ListState,
    view_mode: &mut u8,
    needs_reload: &mut bool,
) -> Option<Option<usize>> {
    match key.code {
        KeyCode::Char('q') | KeyCode::Esc => None,
        // Vim-style navigation
        KeyCode::Char('j') | KeyCode::Down => {
            let selected = list_state.selected().unwrap_or(0);
            Some(Some((selected + 1).min(events.len().saturating_sub(1))))
        }
        KeyCode::Char('k') | KeyCode::Up => {
            let selected = list_state.selected().unwrap_or(0);
            Some(Some(selected.saturating_sub(1)))
        }
        KeyCode::Char('G') | KeyCode::End => Some(Some(events.len().saturating_sub(1))),
        KeyCode::Char('g') | KeyCode::Home => Some(Some(0)),
        KeyCode::PageDown => {
            let selected = list_state.selected().unwrap_or(0);
            Some(Some(
                (selected + PAGE_SIZE).min(events.len().saturating_sub(1)),
            ))
        }
        KeyCode::PageUp => {
            let selected = list_state.selected().unwrap_or(0);
            Some(Some(selected.saturating_sub(PAGE_SIZE)))
        }
        KeyCode::Char('r') => {
            // Reload events (keep same view)
            *needs_reload = true;
            Some(Some(list_state.selected().unwrap_or(0)))
        }
        // View switching
        KeyCode::Char('1') => {
            *view_mode = 0; // week view
            *needs_reload = true;
            Some(Some(0))
        }
        KeyCode::Char('2') => {
            *view_mode = 1; // today view
            *needs_reload = true;
            Some(Some(0))
        }
        KeyCode::Char('3') => {
            *view_mode = 2; // upcoming (30 days) view
            *needs_reload = true;
            Some(Some(0))
        }
        _ => Some(list_state.selected()),
    }
}

/// Handle a mouse event (click to select)
fn handle_mouse(mouse: MouseEvent, events: &[Event], list_state: &mut ListState) {
    match mouse.kind {
        MouseEventKind::ScrollDown => {
            let selected = list_state.selected().unwrap_or(0);
            if selected < events.len().saturating_sub(1) {
                list_state.select(Some(selected + 1));
            }
        }
        MouseEventKind::ScrollUp => {
            let selected = list_state.selected().unwrap_or(0);
            if selected > 0 {
                list_state.select(Some(selected - 1));
            }
        }
        MouseEventKind::Down(_button) => {
            // Calculate which event was clicked based on row position
            // The event list starts at row 3 (after header)
            let clicked_row = mouse.row as usize;
            // Header is 3 rows, so event list starts at row 3
            // Account for scroll offset so clicking maps correctly after scrolling
            let scroll_offset = list_state.offset();
            if clicked_row >= 3 {
                let idx = clicked_row.saturating_sub(3) + scroll_offset;
                if idx < events.len() {
                    list_state.select(Some(idx));
                }
            }
        }
        _ => {}
    }
}

/// Reload events from the database based on the current view mode
fn reload_events(
    conn: &rusqlite::Connection,
    events: &mut Vec<Event>,
    list_state: &mut ListState,
    view_mode: u8,
) {
    let new_events = match view_mode {
        0 => db::get_week_events(conn),
        1 => db::get_today_events(conn),
        2 => db::get_upcoming_events(conn, UPCOMING_DAYS),
        _ => db::get_week_events(conn),
    };

    if let Ok(evts) = new_events {
        *events = evts;
        // Keep selection in bounds
        if list_state.selected().unwrap_or(0) >= events.len() {
            list_state.select(Some(events.len().saturating_sub(1)));
        }
    } // Keep current events on error
}

fn ui(f: &mut Frame, events: &[Event], list_state: &mut ListState, view_mode: u8) {
    let size = f.area();

    // Layout: header + event list + detail pane
    let chunks = Layout::default()
        .constraints([
            Constraint::Length(3), // Header
            Constraint::Min(5),    // Event list
            Constraint::Length(8), // Detail pane
        ])
        .split(size);

    // Header
    let view_label = match view_mode {
        0 => "Week",
        1 => "Today",
        2 => "Upcoming",
        _ => "Week",
    };

    let title =
        Paragraph::new(Line::from(vec![
        Span::styled(
            " 📅 CalD ",
            Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!("{} ", view_label),
            Style::default().fg(Color::White).add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            " [q]uit [j/k]↓↑ [G/g]end/home [PgDn/PgUp]page [1]week [2]today [3]upcoming [r]efresh",
            Style::default().fg(Color::DarkGray),
        ),
    ]))
        .block(
            Block::default()
                .borders(Borders::BOTTOM)
                .style(Style::default().fg(Color::DarkGray)),
        );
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
                Style::default()
                    .fg(Color::Yellow)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(Color::White)
            };

            // Show recurring indicator
            let recurring_marker = if evt.rrule.is_some() { "🔄 " } else { "" };

            ListItem::new(Line::from(vec![
                Span::styled(format!("{} ", marker), Style::default()),
                Span::styled(
                    format!("{:12} ", time_str),
                    Style::default().fg(Color::Cyan),
                ),
                Span::styled(evt.summary.clone(), style),
                Span::styled(
                    recurring_marker.to_string(),
                    Style::default().fg(Color::Magenta),
                ),
            ]))
        })
        .collect();

    let list = List::new(items)
        .block(
            Block::default()
                .borders(Borders::NONE)
                .title(format!("Events ({})", events.len())),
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
                Span::styled("Summary:   ", Style::default().fg(Color::Cyan)),
                Span::raw(&evt.summary),
            ]),
            Line::from(vec![
                Span::styled("Time:       ", Style::default().fg(Color::Cyan)),
                Span::raw(evt.format_time_range()),
            ]),
        ];
        if let Some(loc) = &evt.location {
            lines.push(Line::from(vec![
                Span::styled("Location:   ", Style::default().fg(Color::Cyan)),
                Span::raw(loc),
            ]));
        }
        if let Some(desc) = &evt.description {
            // Truncate long descriptions safely (char-aware to avoid panics on multi-byte UTF-8)
            let display_desc = if desc.chars().count() > 200 {
                let truncated: String = desc.chars().take(200).collect();
                format!("{}...", truncated)
            } else {
                desc.clone()
            };
            lines.push(Line::from(vec![
                Span::styled("Details:    ", Style::default().fg(Color::Cyan)),
                Span::raw(display_desc),
            ]));
        }
        if let Some(rrule) = &evt.rrule {
            lines.push(Line::from(vec![
                Span::styled("Recurring:  ", Style::default().fg(Color::Cyan)),
                Span::styled(rrule, Style::default().fg(Color::Magenta)),
            ]));
        }
        if let Some(tzid) = &evt.tzid {
            lines.push(Line::from(vec![
                Span::styled("Timezone:   ", Style::default().fg(Color::Cyan)),
                Span::raw(tzid),
            ]));
        }
        lines.push(Line::from(vec![
            Span::styled("UID:        ", Style::default().fg(Color::DarkGray)),
            Span::styled(&evt.uid, Style::default().fg(Color::DarkGray)),
        ]));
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
