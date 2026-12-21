use super::{Component, Ctx, ModalOutcome};
use crate::{
    mouse::{self, Command, ModalIntent},
    msg::Action,
};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Clear, Paragraph, Wrap},
};

pub const URL: &str = "https://github.com/peymanAzad/ario-extension";

#[derive(Debug)]
pub struct WelcomeModal {
    pub offer_startup: bool,
}

impl WelcomeModal {
    pub fn handle_intent(&mut self, intent: ModalIntent, _: &Ctx<'_>) -> ModalOutcome {
        match intent {
            ModalIntent::Command(Command::Confirm) if self.offer_startup => {
                ModalOutcome::Emit(Action::EnableLogin)
            }
            ModalIntent::Command(Command::Cancel) => ModalOutcome::Close,
            ModalIntent::Command(Command::OpenExtension) => ModalOutcome::OpenExtension,
            _ => ModalOutcome::Continue,
        }
    }
}

impl Component for WelcomeModal {
    fn handle_key(&mut self, key: KeyEvent, ctx: &Ctx<'_>) -> ModalOutcome {
        if !(key.modifiers - KeyModifiers::SHIFT).is_empty() {
            return ModalOutcome::Continue;
        }
        let command = match key.code {
            KeyCode::Char('y' | 'Y') => Command::Confirm,
            KeyCode::Char('n' | 'N') | KeyCode::Esc | KeyCode::Enter => Command::Cancel,
            KeyCode::Char('o' | 'O') => Command::OpenExtension,
            _ => return ModalOutcome::Continue,
        };
        self.handle_intent(ModalIntent::Command(command), ctx)
    }

    fn render(&mut self, f: &mut Frame, area: Rect, ctx: &Ctx<'_>) {
        let theme = ctx.theme;
        let accent = Style::default()
            .fg(theme.accent)
            .add_modifier(Modifier::BOLD);
        let normal = Style::default().fg(theme.foreground);
        let muted = Style::default().fg(theme.text_muted);
        let width = area.width.min(68);
        let compact = width < 62 || area.height < 15;
        let height = area
            .height
            .saturating_sub(1)
            .min(if compact { 16 } else { 14 });
        let panel = Rect::new(
            area.x + (area.width - width) / 2,
            area.y + (area.height - height) / 2,
            width,
            height,
        );
        let block = Block::bordered()
            .border_style(accent)
            .title(" Ario is now in your browser! ");
        let inner = block.inner(panel);
        f.render_widget(Clear, panel);
        f.render_widget(block, panel);
        let [body, buttons] =
            Layout::vertical([Constraint::Min(0), Constraint::Length(1)]).areas(inner);
        let mut lines = vec![];
        if !compact {
            lines.push(Line::default());
        }
        lines.push(Line::from(if compact {
            "Manage downloads in Chrome and Firefox."
        } else {
            "Send links to Ario and track downloads in Chrome and Firefox."
        }));
        lines.push(Line::styled(URL, accent.add_modifier(Modifier::UNDERLINED)));
        if self.offer_startup {
            if !compact {
                lines.push(Line::default());
            }
            lines.push(Line::styled("Start the Ario daemon at sign-in?", accent));
            lines.push(Line::from(if compact {
                "Use Ario with the TUI closed."
            } else {
                "Keep the extension connected even when the TUI is closed."
            }));
            if !compact {
                lines.push(Line::default());
            }
            lines.push(Line::styled("Change later in server.toml", muted));
            lines.push(Line::styled("[settings]  start_daemon_on_login", normal));
        } else {
            lines.push(Line::default());
            lines.push(Line::from("Open GitHub for installation instructions."));
            lines.push(Line::from(
                "The extension connects to your local Ario daemon.",
            ));
        }
        f.render_widget(
            Paragraph::new(lines)
                .style(normal)
                .centered()
                .wrap(Wrap { trim: true }),
            body,
        );
        if inner.width >= URL.len() as u16 && body.height > 2 {
            let row = if compact { 1 } else { 2 };
            ctx.interactions.borrow_mut().add(
                Rect::new(
                    inner.x + (inner.width - URL.len() as u16) / 2,
                    body.y + row,
                    URL.len() as u16,
                    1,
                ),
                mouse::command(Command::OpenExtension),
            );
        }
        let mut spans = vec![];
        let mut targets = vec![];
        let mut button = |label, cmd, style| {
            targets.push((spans.len(), mouse::command(cmd)));
            spans.push(Span::styled(label, style));
        };
        if self.offer_startup {
            button(
                if compact {
                    " [Y] Yes "
                } else {
                    " [Y] Enable startup "
                },
                Command::Confirm,
                accent,
            );
            button(
                if compact {
                    " [N] No "
                } else {
                    " [N] No thanks "
                },
                Command::Cancel,
                normal,
            );
        } else {
            button(" [Esc] Close ", Command::Cancel, normal);
        }
        button(" [O] GitHub ", Command::OpenExtension, accent);
        let button_width = spans.iter().map(|s| s.width() as u16).sum();
        let padding = buttons.width.saturating_sub(button_width) / 2;
        let buttons = Rect::new(
            buttons.x + padding,
            buttons.y,
            buttons.width - padding,
            buttons.height,
        );
        mouse::spans(ctx.interactions, buttons, &spans, &targets);
        f.render_widget(Line::from(spans), buttons);
    }

    fn hints(&self) -> Vec<(&'static str, &'static str)> {
        vec![("Esc", "Dismiss"), ("o", "Open GitHub")]
    }
}
