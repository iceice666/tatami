//! The history of the clipboard: a list with a search field.

use std::collections::{HashMap, HashSet};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, ensure};
use iced::keyboard::Modifiers;
use iced::keyboard::key::{Key, Named};
use iced::widget::{
    Space, button, column, container, image, mouse_area, opaque, row, scrollable, stack, text,
    text_input,
};
use iced::window::Id;
use iced::{Alignment, Border, ContentFit, Element, Length, Padding};

use super::icons::Icon;
use super::panel_view::scrollbar;
use super::view::{BOLD, input_style};
use crate::action::Action;
use crate::ipc::{Clip, Request};
use crate::theme::Theme;

pub const SEARCH: &str = "clipboard-search";
pub const LIST: &str = "clipboard-list";
const WIDTH: f32 = 640.0;
const LIST_HEIGHT: f32 = 460.0;
const TEXT_ROW: f32 = 44.0;
const IMAGE_ROW: f32 = 92.0;
const SPACING: f32 = 4.0;
/// A list with all entries is slow to draw. The search finds the other ones.
const MAX_ROWS: usize = 100;
/// The largest side of a small picture, in pixels. The screen can have a scale of 2.
const PREVIEW: u32 = 320;

pub struct Clipboard {
    pub window: Id,
    clips: Vec<Clip>,
    query: String,
    /// The indexes of the entries that match, with the newest first.
    found: Vec<usize>,
    selected: usize,
    /// The first press on "Clear all" asks for a second one.
    clear: bool,
    /// The position of the list, in pixels.
    scroll: f32,
    previews: HashMap<u64, image::Handle>,
    requested: HashSet<u64>,
}

#[derive(Debug, Clone)]
pub enum Message {
    Query(String),
    Key(Key, Modifiers),
    Copy(u64),
    Remove(u64),
    Clear,
    Scrolled(f32),
    /// The small picture of an entry, or `None` if its data is not a picture.
    Preview(u64, Option<image::Handle>),
    ClickOutside,
}

/// What the shell must do after a message.
#[derive(Debug, Default)]
pub struct Outcome {
    pub close: bool,
    pub request: Option<Request>,
    /// The new position of the list, in pixels.
    pub scroll: Option<f32>,
    /// The entries that need a small picture.
    pub load: Vec<u64>,
}

impl Clipboard {
    pub fn new(window: Id, clips: Vec<Clip>) -> Self {
        let mut clipboard = Self {
            window,
            clips,
            query: String::new(),
            found: Vec::new(),
            selected: 0,
            clear: false,
            scroll: 0.0,
            previews: HashMap::new(),
            requested: HashSet::new(),
        };
        clipboard.search();
        clipboard
    }

    fn search(&mut self) {
        let texts = self.clips.iter().map(|clip| &*clip.text);
        self.found = search(&self.query, texts);
        self.selected = self.selected.min(self.found.len().saturating_sub(1));
    }

    fn rows(&self) -> impl Iterator<Item = &Clip> {
        let found = self.found.iter().take(MAX_ROWS);
        found.map(|index| &self.clips[*index])
    }

    pub fn update(&mut self, message: Message) -> Outcome {
        let was_clear = std::mem::take(&mut self.clear);
        let mut outcome = Outcome::default();
        match message {
            Message::Query(query) => {
                self.query = query;
                self.selected = 0;
                self.search();
                outcome.scroll = Some(0.0);
            }
            Message::Key(Key::Named(key), modifiers) => {
                outcome = self.press(key, modifiers);
                // Shift is also a key, and it changes nothing.
                self.clear = was_clear && !outcome.close;
            }
            Message::Key(..) => {}
            Message::Copy(id) => outcome = copy(id),
            Message::Remove(id) => outcome.request = Some(self.remove(id)),
            Message::Clear if was_clear => {
                outcome.close = true;
                outcome.request = Some(Request::Action(Action::ClearClipboard));
            }
            Message::Clear => self.clear = true,
            Message::Scrolled(scroll) => {
                self.scroll = scroll;
                self.clear = was_clear;
            }
            Message::Preview(id, preview) => {
                self.previews.extend(preview.map(|preview| (id, preview)));
                self.clear = was_clear;
            }
            Message::ClickOutside => outcome.close = true,
        }
        outcome.load = self.missing_previews();
        outcome
    }

    /// The pictures near the visible part of the list. The next ones come after a movement.
    pub fn missing_previews(&mut self) -> Vec<u64> {
        let mut top = 0.0;
        let mut missing = Vec::new();
        let visible = self.scroll - LIST_HEIGHT..self.scroll + 2.0 * LIST_HEIGHT;
        for clip in self.found.iter().take(MAX_ROWS) {
            let clip = &self.clips[*clip];
            if clip.is_image && visible.contains(&top) && self.requested.insert(clip.id) {
                missing.push(clip.id);
            }
            top += height(clip) + SPACING;
        }
        missing
    }

    fn press(&mut self, key: Named, modifiers: Modifiers) -> Outcome {
        let last = self.rows().count().saturating_sub(1);
        let selected = self.rows().nth(self.selected).map(|clip| clip.id);
        self.selected = match key {
            Named::ArrowDown => (self.selected + 1).min(last),
            Named::ArrowUp => self.selected.saturating_sub(1),
            Named::PageDown => (self.selected + 8).min(last),
            Named::PageUp => self.selected.saturating_sub(8),
            Named::Enter => return selected.map(copy).unwrap_or_default(),
            // The search field also uses this key.
            Named::Delete if self.query.is_empty() || modifiers.shift() => {
                let request = selected.map(|id| self.remove(id));
                return Outcome {
                    request,
                    ..Outcome::default()
                };
            }
            Named::Escape if self.query.is_empty() => {
                return Outcome {
                    close: true,
                    ..Outcome::default()
                };
            }
            Named::Escape => return self.update(Message::Query(String::new())),
            _ => return Outcome::default(),
        };
        Outcome {
            scroll: self.scroll_to_selected(),
            ..Outcome::default()
        }
    }

    /// The shortest movement of the list that makes the selected entry visible.
    fn scroll_to_selected(&mut self) -> Option<f32> {
        let heights: Vec<_> = self.rows().map(|clip| height(clip) + SPACING).collect();
        let top: f32 = heights.iter().take(self.selected).sum();
        let bottom = top + heights.get(self.selected)?;
        let new = self.scroll.min(top).max(bottom - LIST_HEIGHT);
        if new == self.scroll {
            return None;
        }
        self.scroll = new;
        Some(new)
    }

    fn remove(&mut self, id: u64) -> Request {
        self.clips.retain(|clip| clip.id != id);
        self.search();
        Request::Action(Action::RemoveClip { id })
    }

    pub fn view(&self, theme: Theme) -> Element<'_, Message> {
        let input = text_input("Search the clipboard", &self.query)
            .id(SEARCH)
            .on_input(Message::Query)
            .size(16)
            .padding([9, 14])
            .style(move |_, _| input_style(theme, 0.75));
        let list: Element<'_, Message> = if self.found.is_empty() {
            let content = match self.clips.is_empty() {
                true => "The history is empty",
                false => "No results",
            };
            container(text(content).size(15).color(theme.label_dim))
                .center_x(Length::Fill)
                .center_y(LIST_HEIGHT)
                .into()
        } else {
            let rows = self.rows().enumerate();
            let rows = rows.map(|(index, clip)| self.view_clip(clip, index, theme));
            let more = (self.found.len() > MAX_ROWS).then(|| {
                let content = "Type some text to find older entries";
                container(text(content).size(13).color(theme.label_dim)).padding(8)
            });
            let rows = column(rows).push(more).spacing(SPACING);
            scrollable(container(rows).padding(Padding::ZERO.right(10)))
                .id(LIST)
                .height(LIST_HEIGHT)
                .on_scroll(|view| Message::Scrolled(view.absolute_offset().y))
                .direction(scrollable::Direction::Vertical(
                    scrollable::Scrollbar::new().width(4).scroller_width(4),
                ))
                .style(move |_, _| scrollbar(theme))
                .into()
        };
        let keys = "Enter copies the entry, and Delete removes it";
        let clear = match self.clear {
            true => ("Press again to clear all", theme.red),
            false => ("Clear all", theme.label),
        };
        let clear = button(text(clear.0).size(13).font(BOLD).color(clear.1))
            .padding([5, 10])
            .on_press_maybe((!self.clips.is_empty()).then_some(Message::Clear))
            .style(move |_, status| hovered(status, theme));
        let footer = row![
            text(keys).size(13).color(theme.label_dim),
            Space::new().width(Length::Fill),
            clear,
        ]
        .align_y(Alignment::Center);
        let card = container(column![input, list, footer].spacing(12))
            .width(WIDTH)
            .padding(Padding::new(18.0).bottom(12))
            .style(move |_| container::Style {
                text_color: Some(theme.label),
                background: Some(theme.glass_thick.into()),
                border: Border {
                    color: theme.rim,
                    width: 1.0,
                    radius: 22.0.into(),
                },
                ..Default::default()
            });
        let outside = mouse_area(Space::new().width(Length::Fill).height(Length::Fill))
            .on_press(Message::ClickOutside);
        stack![outside, container(opaque(card)).center(Length::Fill)].into()
    }

    fn view_clip<'a>(&'a self, clip: &'a Clip, index: usize, theme: Theme) -> Element<'a, Message> {
        let is_selected = index == self.selected;
        // The selected row has the accent as its background.
        let (ink, faint) = if is_selected {
            (theme.on_accent, theme.on_accent.scale_alpha(0.8))
        } else {
            (theme.label, theme.label_dim)
        };
        let content: Element<'_, Message> = match self.previews.get(&clip.id) {
            Some(preview) => row![
                image(preview.clone())
                    .content_fit(ContentFit::Contain)
                    .height(IMAGE_ROW - 16.0),
                text(&clip.text).size(13).color(faint),
            ]
            .spacing(12)
            .align_y(Alignment::Center)
            .into(),
            None => text(&clip.text)
                .size(14)
                .wrapping(text::Wrapping::None)
                .into(),
        };
        let content = container(content)
            .width(Length::Fill)
            .height(Length::Fill)
            .align_y(Alignment::Center)
            .clip(true);
        let copy = button(content)
            .width(Length::Fill)
            .height(height(clip))
            .padding([0, 12])
            .on_press(Message::Copy(clip.id))
            .style(move |_, status| {
                let mut style = hovered(status, theme);
                if is_selected {
                    style.background = Some(theme.accent.into());
                    style.text_color = ink;
                }
                style
            });
        let remove = button(Icon::Clear.view(16.0, theme.label_dim))
            .padding(8)
            .on_press(Message::Remove(clip.id))
            .style(move |_, status| hovered(status, theme));
        row![copy, remove]
            .spacing(4)
            .align_y(Alignment::Center)
            .into()
    }
}

fn hovered(status: button::Status, theme: Theme) -> button::Style {
    let is_hovered = matches!(status, button::Status::Hovered | button::Status::Pressed);
    button::Style {
        background: is_hovered.then(|| theme.fill.into()),
        text_color: theme.label,
        border: Border {
            radius: 12.0.into(),
            ..Default::default()
        },
        ..Default::default()
    }
}

fn copy(id: u64) -> Outcome {
    Outcome {
        close: true,
        request: Some(Request::Action(Action::CopyClip { id })),
        ..Outcome::default()
    }
}

fn height(clip: &Clip) -> f32 {
    if clip.is_image { IMAGE_ROW } else { TEXT_ROW }
}

/// The entries that contain all words. The newest entry stays the first one.
fn search<'a>(query: &str, texts: impl Iterator<Item = &'a str>) -> Vec<usize> {
    let query = query.to_lowercase();
    let words: Vec<_> = query.split_whitespace().collect();
    let is_match = |text: &str| {
        let text = text.to_lowercase();
        words.iter().all(|word| text.contains(word))
    };
    let found = texts.enumerate().filter(|(_, text)| is_match(text));
    found.map(|(index, _)| index).collect()
}

/// Reads the picture of an entry. This can take some time.
pub fn preview(id: u64) -> Result<image::Handle> {
    let mut cliphist = Command::new("cliphist");
    let cliphist = cliphist.args(["decode", &id.to_string()]);
    let output = cliphist.stdin(Stdio::null()).output();
    let output = output.context("cannot run cliphist")?;
    ensure!(output.status.success(), "the entry does not exist");
    let picture = ::image::load_from_memory(&output.stdout)?;
    let picture = picture.thumbnail(PREVIEW, PREVIEW).into_rgba8();
    let (width, height) = picture.dimensions();
    Ok(image::Handle::from_rgba(width, height, picture.into_raw()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clipboard(count: u64) -> Clipboard {
        let clips = (0..count).map(|id| Clip {
            id,
            text: format!("text {id}"),
            is_image: id % 10 == 9,
        });
        Clipboard::new(Id::unique(), clips.collect())
    }

    fn press(clipboard: &mut Clipboard, key: Named) -> Outcome {
        clipboard.update(Message::Key(Key::Named(key), Modifiers::empty()))
    }

    #[test]
    fn the_search_keeps_the_order_of_time() {
        let texts = ["git push origin", "登入密碼", "a push to Git", "gist"];
        let search = |query| search(query, texts.into_iter());
        assert_eq!(search("git push"), [0, 2]);
        assert_eq!(search("PUSH"), [0, 2]);
        assert_eq!(search("密碼"), [1]);
        assert_eq!(search(""), [0, 1, 2, 3]);
        assert!(search("gpo").is_empty());
    }

    #[test]
    fn the_keys_select_copy_and_remove() {
        let mut clipboard = clipboard(20);
        press(&mut clipboard, Named::ArrowDown);
        let outcome = press(&mut clipboard, Named::Delete);
        let request = Request::Action(Action::RemoveClip { id: 1 });
        assert_eq!(outcome.request, Some(request));
        let outcome = press(&mut clipboard, Named::Enter);
        let request = Request::Action(Action::CopyClip { id: 2 });
        assert_eq!((outcome.request, outcome.close), (Some(request), true));

        clipboard.update(Message::Query("text 12".into()));
        // The search field uses the key.
        assert_eq!(press(&mut clipboard, Named::Delete).request, None);
        assert!(!press(&mut clipboard, Named::Escape).close);
        assert!(press(&mut clipboard, Named::Escape).close);
    }

    #[test]
    fn the_selected_entry_is_visible() {
        let mut clipboard = clipboard(40);
        assert_eq!(press(&mut clipboard, Named::ArrowDown).scroll, None);
        for _ in 0..3 {
            press(&mut clipboard, Named::PageDown);
        }
        // Entry 25 is the last visible one. Two of the 26 entries are pictures.
        let bottom = 24.0 * (TEXT_ROW + SPACING) + 2.0 * (IMAGE_ROW + SPACING);
        assert_eq!(clipboard.scroll, bottom - LIST_HEIGHT);
        assert_eq!(press(&mut clipboard, Named::ArrowUp).scroll, None);
        clipboard.selected = 0;
        assert_eq!(press(&mut clipboard, Named::ArrowUp).scroll, Some(0.0));
    }

    #[test]
    fn clear_needs_a_second_press() {
        let mut clipboard = clipboard(3);
        assert_eq!(clipboard.update(Message::Clear).request, None);
        clipboard.update(Message::Query("t".into()));
        assert_eq!(clipboard.update(Message::Clear).request, None);
        let outcome = clipboard.update(Message::Clear);
        let request = Request::Action(Action::ClearClipboard);
        assert_eq!(outcome.request, Some(request));
    }

    #[test]
    fn only_the_near_pictures_load() {
        let mut clipboard = clipboard(100);
        assert_eq!(clipboard.missing_previews(), [9]);
        assert!(clipboard.missing_previews().is_empty());
        assert_eq!(clipboard.update(Message::Scrolled(900.0)).load, [19, 29]);
    }
}
