use std::time::{Duration, Instant};

use iced::widget::text::Wrapping;
use iced::widget::{
    Canvas, Shader, Space, button, column, container, image, row, stack, text, text_input,
};
use iced::{Center, Color, ContentFit, Element, Fill, window};

use super::effects::{FlowerSpinner, GlassClock, RainDrops, ease_out_cubic, lerp};
use super::sessions::Choices;
use super::style::{button_style, glass, password_style};
use super::{LockScreen, Message, Mode, PASSWORD};

const RAIN_INTENSITY: f32 = 0.96;
const FIELD: (f32, f32) = (200.0, 45.0);
const TEXT_SIZE: f32 = 16.0;
const STATUS_WIDTH: f32 = 480.0;
/// The space below the password field, and below the status.
const FIELD_BOTTOM: f32 = 84.0;
const STATUS_BOTTOM: f32 = 54.0;
/// The time until the password field becomes a circle.
const CIRCLE_TIME: Duration = Duration::from_millis(260);

impl LockScreen {
    pub(super) fn preview_view(&self) -> Element<'_, Message> {
        self.view(self.preview)
    }

    pub(super) fn view(&self, window: window::Id) -> Element<'_, Message> {
        let background = image(self.background.clone())
            .width(Fill)
            .height(Fill)
            .content_fit(ContentFit::Cover);
        let time = self.start.elapsed().as_secs_f32();
        let rain = Shader::new(RainDrops::new(window, time, RAIN_INTENSITY))
            .width(Fill)
            .height(Fill);
        let content = match self.mode {
            Mode::Idle => {
                let clock = GlassClock::new(window, self.date.clone(), self.time.clone());
                Shader::new(clock).width(Fill).height(Fill).into()
            }
            Mode::Typing => self.password_view(None),
            Mode::Checking { since } => self.password_view(Some(since)),
        };
        let choices = self.choices.as_ref().map(choices_view);
        stack![background, rain, content].push(choices).into()
    }

    fn password_view(&self, checking: Option<Instant>) -> Element<'_, Message> {
        let failed = self.has_failed;
        let field = match checking {
            Some(since) => spinner(since.elapsed()),
            None => {
                let input = text_input("", &self.password)
                    .id(PASSWORD)
                    .on_input(Message::Password)
                    .on_submit(Message::Submit)
                    .secure(true)
                    .padding([6, 18])
                    .size(20)
                    .style(move |_, _| password_style(failed));
                container(input)
                    .width(FIELD.0)
                    .height(FIELD.1)
                    .align_y(Center)
                    .style(move |_| glass(failed))
                    .into()
            }
        };
        let status = match self.status.as_str() {
            "" if checking.is_some() => Some("Verifying…"),
            "" => None,
            status => Some(status),
        };
        let bottom = match status {
            Some(_) => STATUS_BOTTOM,
            None => FIELD_BOTTOM,
        };
        column![Space::new().height(Fill), field]
            .push(status.map(|status| status_view(status, failed)))
            .push(Space::new().height(bottom))
            .spacing(if status.is_some() { 12 } else { 0 })
            .align_x(Center)
            .width(Fill)
            .into()
    }
}

fn spinner<'a>(elapsed: Duration) -> Element<'a, Message> {
    let progress = (elapsed.as_secs_f32() / CIRCLE_TIME.as_secs_f32()).min(1.0);
    let progress = ease_out_cubic(progress);
    let width = lerp(FIELD.0, FIELD.1, progress);
    container(
        Canvas::new(FlowerSpinner::new(elapsed))
            .width(44)
            .height(44),
    )
    .center_x(width)
    .center_y(FIELD.1)
    .style(|_| glass(false))
    .into()
}

fn status_view(status: &str, failed: bool) -> Element<'_, Message> {
    let color = if failed {
        Color::from_rgba(1.0, 0.84, 0.86, 0.94)
    } else {
        Color::from_rgba(1.0, 1.0, 1.0, 0.74)
    };
    let status = text(status)
        .size(TEXT_SIZE)
        .color(color)
        .align_x(Center)
        .wrapping(Wrapping::WordOrGlyph);
    container(status)
        .padding([6, 16])
        .max_width(STATUS_WIDTH)
        .style(move |_| glass(failed))
        .into()
}

/// The user and the session on the left, and the power on the right.
fn choices_view(choices: &Choices) -> Element<'_, Message> {
    let session = choices.session();
    let session = session.map_or("No session", |session| session.name.as_str());
    let buttons = row![
        choice(choices.user().unwrap_or("No user"), Message::NextUser),
        choice(session, Message::NextSession),
        Space::new().width(Fill),
        choice("Restart", Message::Restart),
        choice("Shut down", Message::ShutDown),
    ];
    container(buttons.spacing(12))
        .padding(24)
        .align_bottom(Fill)
        .into()
}

fn choice(label: &str, message: Message) -> Element<'_, Message> {
    button(text(label).size(TEXT_SIZE))
        .padding([8, 18])
        .style(|_, status| button_style(status))
        .on_press(message)
        .into()
}
