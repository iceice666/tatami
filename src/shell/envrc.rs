//! Asks the user whether direnv can load the `.envrc` file of a new worktree.

use iced::widget::{Button, button, column, container, row, scrollable, space, text};
use iced::window::Id;
use iced::{Border, Color, Element, Font, Length};
use iced_exwlshell::reexport::{
    Anchor, BlurOption, KeyboardInteractivity, Layer, LayerSize, NewLayerShellSettings,
    OutputOption,
};

use super::view::BOLD;
use crate::action::Action;
use crate::ipc::{AskEnvrc, Request};
use crate::theme::Theme;

pub struct Question {
    pub window: Id,
    pub ask: AskEnvrc,
}

/// A button at the end of a dialog.
pub fn choice<'a, Message: Clone + 'a>(
    label: &'a str,
    message: Message,
    color: Color,
) -> Button<'a, Message> {
    button(text(label).size(15))
        .padding([8, 18])
        .on_press(message)
        .style(move |_, status| {
            let is_hovered = status != button::Status::Active;
            let alpha = if is_hovered { 0.24 } else { 0.12 };
            button::Style {
                background: Some(color.scale_alpha(alpha).into()),
                text_color: color,
                border: Border {
                    radius: 12.0.into(),
                    ..Default::default()
                },
                ..Default::default()
            }
        })
}

impl Question {
    /// Allows only the content that the user can see in the dialog.
    pub fn allow(self) -> Request {
        Request::Action(Action::AllowEnvrc {
            path: self.ask.path,
            content: self.ask.content,
        })
    }

    pub fn layer(&self) -> NewLayerShellSettings {
        NewLayerShellSettings {
            size: LayerSize::px(680, 460),
            layer: Layer::Top,
            anchor: Anchor::empty(),
            exclusive_zone: Some(0),
            // The user can continue to type in the new terminal.
            keyboard_interactivity: KeyboardInteractivity::None,
            output_option: self
                .ask
                .output
                .clone()
                .map_or(OutputOption::Active, OutputOption::OutputName),
            namespace: Some("tatami-envrc".into()),
            blur_option: BlurOption::FullRegion,
            ..Default::default()
        }
    }

    /// `answer` makes the message from the answer: whether direnv can load the file.
    pub fn view<Message: Clone + 'static>(
        &self,
        theme: Theme,
        answer: fn(bool) -> Message,
    ) -> Element<'_, Message> {
        let content = container(
            scrollable(
                container(text(&self.ask.content).size(14).font(Font::MONOSPACE))
                    .padding(12)
                    .width(Length::Fill),
            )
            .height(Length::Fill),
        )
        .style(move |_| container::Style {
            background: Some(theme.fill.into()),
            border: Border {
                radius: 12.0.into(),
                ..Default::default()
            },
            ..Default::default()
        });
        let card = column![
            text("Allow direnv to load this file?").size(20).font(BOLD),
            text(self.ask.path.display().to_string()).size(14),
            text("It is not the same as the allowed file of the main worktree.").size(14),
            content,
            row![
                space::horizontal(),
                choice("Do not allow", answer(false), theme.label),
                choice("Allow", answer(true), theme.accent),
            ]
            .spacing(12),
        ]
        .spacing(12);
        container(card)
            .padding(24)
            .width(Length::Fill)
            .height(Length::Fill)
            .style(move |_| container::Style {
                background: Some(theme.glass_thick.into()),
                border: Border {
                    color: theme.rim,
                    width: 1.0,
                    radius: 20.0.into(),
                },
                ..Default::default()
            })
            .into()
    }
}
