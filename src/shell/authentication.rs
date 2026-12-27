//! The dialog that asks for the password when a program needs more rights.

use iced::keyboard::key::Named;
use iced::widget::{column, container, opaque, row, scrollable, space, stack, text, text_input};
use iced::window::Id;
use iced::{Alignment, Border, Color, Element, Length};

use super::envrc::choice;
use super::icons::Icon;
use super::panel_view::scrollbar;
use super::view::{BOLD, input_style};
use crate::system::Secret;
use crate::system::polkit::{Authentication, AuthenticationControl};
use crate::theme::Theme;

pub const INPUT: &str = "authentication-input";
const WIDTH: f32 = 460.0;

pub struct Dialog {
    pub window: Id,
    /// The ID of the question.
    id: u64,
    answer: Secret,
}

#[derive(Debug, Clone)]
pub enum Message {
    Answer(Secret),
    Key(Named),
    Submit,
    Cancel,
}

impl Dialog {
    pub fn new(window: Id, id: u64) -> Self {
        Self {
            window,
            id,
            answer: Secret::default(),
        }
    }

    /// Shows a different question. The answer to the old one must not go to a different program.
    pub fn set_question(&mut self, id: u64) {
        if self.id != id {
            *self = Self::new(self.window, id);
        }
    }

    pub fn update(&mut self, message: Message) -> Option<AuthenticationControl> {
        match message {
            Message::Answer(answer) => {
                self.answer = answer;
                None
            }
            Message::Submit => Some(AuthenticationControl::Answer {
                id: self.id,
                text: std::mem::take(&mut self.answer),
            }),
            Message::Cancel | Message::Key(Named::Escape) => {
                Some(AuthenticationControl::Cancel { id: self.id })
            }
            Message::Key(_) => None,
        }
    }

    pub fn view<'a>(&'a self, question: &'a Authentication, theme: Theme) -> Element<'a, Message> {
        let small = |content: &'a str, color| text(content).size(14).color(color);
        let dim = theme.text.scale_alpha(0.6);
        let title = row![
            Icon::Lock.view(26.0, theme.primary),
            text("A program needs your permission").size(19).font(BOLD),
        ]
        .spacing(12)
        .align_y(Alignment::Center);
        let prompt = match &*question.prompt {
            "" => "Password",
            prompt => prompt,
        };
        let input = text_input(prompt, &self.answer.0)
            .id(INPUT)
            .secure(!question.visible)
            .size(16)
            .padding([10, 14])
            .style(move |_, _| input_style(theme, 0.75));
        // The field stays the same while the helper works, so it keeps the focus.
        let input = match question.busy {
            true => input,
            false => input
                .on_input(|text| Message::Answer(Secret(text)))
                .on_submit(Message::Submit),
        };
        let state = match (&question.error, &question.info) {
            (Some(error), _) => small(error, theme.error),
            (None, Some(info)) => small(info, theme.text),
            (None, None) if question.busy => small("Please wait…", dim),
            (None, None) => small("", dim),
        };
        let user = format!("Password of {}", question.user);
        let content = column![
            title,
            // The command can be long. The user must be able to read all of it.
            container(
                scrollable(text(&question.message).size(15).width(Length::Fill))
                    .style(move |_, _| scrollbar(theme)),
            )
            .max_height(240),
            column![text(user).size(13).color(dim), input, state].spacing(8),
            row![
                text(&question.action)
                    .size(12)
                    .color(dim)
                    .width(Length::Fill),
                space::horizontal().width(8),
                choice("Cancel", Message::Cancel, theme.text),
                choice("Allow", Message::Submit, theme.primary),
            ]
            .spacing(8)
            .align_y(Alignment::Center),
        ]
        .spacing(16);
        let card = container(content)
            .width(WIDTH)
            .padding(24)
            .style(move |_| container::Style {
                text_color: Some(theme.text),
                background: Some(theme.surface.into()),
                border: Border {
                    color: theme.outline.scale_alpha(0.34),
                    width: 1.0,
                    radius: 22.0.into(),
                },
                ..Default::default()
            });
        // The rest of the screen is dark, because no other window gets the keys.
        let behind = container(space::horizontal())
            .width(Length::Fill)
            .height(Length::Fill)
            .style(|_| container::Style {
                background: Some(Color::BLACK.scale_alpha(0.45).into()),
                ..Default::default()
            });
        stack![opaque(behind), container(card).center(Length::Fill)].into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_answer_goes_only_to_its_question() {
        let mut dialog = Dialog::new(Id::unique(), 1);
        dialog.update(Message::Answer(Secret("abc".into())));
        dialog.set_question(1);
        let answer = |id, text: &str| {
            let text = Secret(text.into());
            Some(AuthenticationControl::Answer { id, text })
        };
        assert_eq!(dialog.update(Message::Submit), answer(1, "abc"));
        assert_eq!(dialog.update(Message::Submit), answer(1, ""));
        dialog.update(Message::Answer(Secret("abc".into())));
        dialog.set_question(2);
        assert_eq!(dialog.update(Message::Submit), answer(2, ""));
    }
}
