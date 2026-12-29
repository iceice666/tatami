//! The window where the user selects the files for an app.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fmt;
use std::path::{Path, PathBuf};

use chrono::Local;
use iced::keyboard::Modifiers;
use iced::keyboard::key::{Key, Named};
use iced::widget::{
    Space, button, checkbox, column, container, image, mouse_area, pick_list, row, scrollable,
    text, text_input,
};
use iced::window::Id;
use iced::{Alignment, Border, Color, ContentFit, Element, Length, Padding, Size};

use super::envrc::choice;
use super::files::{self, Check, Column, Entry, Place};
use super::icons::{Icon, picture};
use super::panel_view::scrollbar;
use super::view::{BOLD, input_style};
use crate::system::images::{self, file_url};
use crate::system::portal::{Extra, FileAnswer, FileControl, FileQuestion, FileTask};
use crate::theme::Theme;

/// The compositor opens the windows with this ID as floating windows.
pub const APP_ID: &str = "tatami-files";
pub const SIZE: (u32, u32) = (900, 600);
const SIDEBAR: f32 = 190.0;
const ROW: f32 = 34.0;
const ICON: f32 = 22.0;
/// The space for the scroll bar.
const BAR: f32 = 10.0;
/// The largest side of a small picture, in pixels. The screen can have a scale of 2.
const PREVIEW: u32 = 64;
const PAGE: usize = 10;

/// What the next dialog also uses.
#[derive(Debug, Clone, Default)]
pub struct Settings {
    folder: Option<PathBuf>,
    shows_hidden: bool,
    column: Column,
    is_reversed: bool,
}

pub struct Chooser {
    pub window: Id,
    question: FileQuestion,
    home: PathBuf,
    places: Vec<Vec<Place>>,
    settings: Settings,
    folder: PathBuf,
    entries: Vec<Entry>,
    /// The indexes of the entries that the list shows, in this order.
    shown: Vec<usize>,
    selected: BTreeSet<PathBuf>,
    /// The entry that the keys move, and the other end of a selection with Shift.
    current: Option<PathBuf>,
    anchor: Option<PathBuf>,
    /// The text of the search, or the name of the new file.
    input: String,
    error: Option<String>,
    back: Vec<PathBuf>,
    forward: Vec<PathBuf>,
    /// The folder that the program reads now.
    loading: Option<Loading>,
    loads: u64,
    step: Step,
    modifiers: Modifiers,
    scroll: f32,
    size: Size,
    previews: HashMap<PathBuf, image::Handle>,
    requested: HashSet<PathBuf>,
}

struct Loading {
    number: u64,
    folder: PathBuf,
    travel: Travel,
    /// The text that stays in the field.
    input: Option<String>,
    /// The user typed a path and pressed Enter before the list was ready.
    must_accept: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Travel {
    New,
    Back,
    Forward,
    /// Reads the same folder again.
    Stay,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Step {
    Select,
    /// Asks whether the new file can replace this one.
    Replace(PathBuf),
    /// Asks for the name of a new folder.
    NewFolder(String),
}

#[derive(Debug, Clone)]
pub enum Message {
    Input(String),
    Key {
        key: Key,
        modifiers: Modifiers,
        repeat: bool,
    },
    Modifiers(Modifiers),
    Resized(Size),
    Scrolled(f32),
    Loaded(u64, Result<Vec<Entry>, String>),
    Preview(PathBuf, Option<image::Handle>),
    Click(PathBuf),
    DoubleClick(PathBuf),
    Go(PathBuf),
    Back,
    Forward,
    ToggleHidden,
    Sort(Column),
    Filter(usize),
    Extra(usize, String),
    NewFolder,
    FolderName(String),
    /// Goes back from a question to the list.
    Return,
    Accept,
    /// Answers "yes" to the question in `Step`.
    Confirm,
    Cancel,
}

/// What the shell must do after a message.
#[derive(Debug, Default)]
pub struct Outcome {
    pub control: Option<FileControl>,
    /// The number of this work, and the folder that the shell must read.
    pub load: Option<(u64, PathBuf)>,
    /// The text input that gets the keys.
    pub focus: Option<String>,
    /// Selects this number of letters at the start of the name.
    pub select: Option<usize>,
    /// The new position of the list, in pixels.
    pub scroll: Option<f32>,
    /// The pictures that need a small version.
    pub previews: Vec<PathBuf>,
}

impl Chooser {
    pub fn new(window: Id, question: FileQuestion, settings: Settings) -> (Self, Outcome) {
        let home = std::env::home_dir().unwrap_or_else(|| "/".into());
        let folder = question.folder.clone().or(settings.folder.clone());
        let folder = folder.filter(|folder| folder.is_dir());
        let folder = folder.unwrap_or_else(|| home.clone());
        let input = match &question.task {
            FileTask::Save { name } => name.clone(),
            _ => String::new(),
        };
        let mut chooser = Self {
            window,
            question,
            places: files::places(&home),
            home,
            settings,
            folder: folder.clone(),
            entries: Vec::new(),
            shown: Vec::new(),
            selected: BTreeSet::new(),
            current: None,
            anchor: None,
            input,
            error: None,
            back: Vec::new(),
            forward: Vec::new(),
            loading: None,
            loads: 0,
            step: Step::Select,
            modifiers: Modifiers::empty(),
            scroll: 0.0,
            size: Size::new(SIZE.0 as f32, SIZE.1 as f32),
            previews: HashMap::new(),
            requested: HashSet::new(),
        };
        let input = chooser.input.clone();
        let outcome = chooser.read(folder, Travel::Stay, Some(input));
        (chooser, outcome)
    }

    pub fn id(&self) -> u64 {
        self.question.id
    }

    pub fn title(&self) -> &str {
        match (&*self.question.title, &self.question.task) {
            ("", FileTask::Open { multiple: false }) => "Open file",
            ("", FileTask::Open { multiple: true }) => "Open files",
            ("", FileTask::Save { .. }) => "Save file",
            ("", FileTask::OpenFolder { .. } | FileTask::SaveAll { .. }) => "Select a folder",
            (title, _) => title,
        }
    }

    pub fn parent(&self) -> &str {
        &self.question.parent
    }

    /// The settings for the next dialog.
    pub fn settings(&self) -> Settings {
        Settings {
            folder: Some(self.folder.clone()),
            ..self.settings.clone()
        }
    }

    pub fn input_id(&self) -> String {
        format!("files-input-{}", self.question.id)
    }

    fn folder_input_id(&self) -> String {
        format!("files-new-folder-{}", self.question.id)
    }

    pub fn list_id(&self) -> String {
        format!("files-list-{}", self.question.id)
    }

    /// Selects the name without its ending, so that the user can type a new one.
    pub fn opened(&self) -> Outcome {
        let name = Path::new(&self.input).file_stem();
        let letters = name.map(|name| name.to_string_lossy().chars().count());
        Outcome {
            focus: Some(self.input_id()),
            select: letters.filter(|_| self.is_saving()),
            ..Outcome::default()
        }
    }

    /// Whether the text input has the name of a new file, and not a search.
    fn is_saving(&self) -> bool {
        matches!(self.question.task, FileTask::Save { .. })
    }

    /// Whether the result is a folder.
    fn wants_folder(&self) -> bool {
        matches!(
            self.question.task,
            FileTask::OpenFolder { .. } | FileTask::SaveAll { .. }
        )
    }

    fn is_multiple(&self) -> bool {
        matches!(
            self.question.task,
            FileTask::Open { multiple: true } | FileTask::OpenFolder { multiple: true }
        )
    }

    fn can_select(&self, entry: &Entry) -> bool {
        entry.is_folder || !self.wants_folder()
    }

    pub fn update(&mut self, message: Message) -> Outcome {
        let mut outcome = match message {
            Message::Input(text) => self.set_input(text),
            Message::Key {
                key,
                modifiers,
                repeat,
            } => {
                self.modifiers = modifiers;
                self.press(&key, modifiers, repeat)
            }
            Message::Modifiers(modifiers) => {
                self.modifiers = modifiers;
                Outcome::default()
            }
            Message::Resized(size) => {
                self.size = size;
                Outcome::default()
            }
            Message::Scrolled(scroll) => {
                self.scroll = scroll;
                Outcome::default()
            }
            Message::Loaded(number, result) => self.loaded(number, result),
            Message::Preview(path, preview) => {
                self.previews.extend(preview.map(|preview| (path, preview)));
                Outcome::default()
            }
            Message::Click(path) => {
                self.click(&path);
                self.focus()
            }
            Message::DoubleClick(path) => self.open(&path),
            Message::Go(folder) => self.go(folder),
            Message::Back => match self.back.last().cloned() {
                Some(folder) => self.read(folder, Travel::Back, None),
                None => self.focus(),
            },
            Message::Forward => match self.forward.last().cloned() {
                Some(folder) => self.read(folder, Travel::Forward, None),
                None => self.focus(),
            },
            Message::ToggleHidden => {
                self.settings.shows_hidden = !self.settings.shows_hidden;
                self.arrange();
                self.focus()
            }
            Message::Sort(column) => {
                let settings = &mut self.settings;
                settings.is_reversed = settings.column == column && !settings.is_reversed;
                settings.column = column;
                self.arrange();
                self.focus()
            }
            Message::Filter(index) => {
                self.question.filter = Some(index);
                self.arrange();
                self.focus()
            }
            Message::Extra(index, value) => {
                if let Some(extra) = self.question.extras.get_mut(index) {
                    extra.value = value;
                }
                self.focus()
            }
            Message::NewFolder => {
                self.error = None;
                self.step = Step::NewFolder(String::new());
                self.focus()
            }
            Message::FolderName(name) => {
                if let Step::NewFolder(old) = &mut self.step {
                    *old = name;
                    self.error = None;
                }
                Outcome::default()
            }
            Message::Return => {
                self.step = Step::Select;
                self.error = None;
                self.focus()
            }
            Message::Accept => self.accept(),
            Message::Confirm => self.confirm(),
            Message::Cancel => Outcome {
                control: Some(FileControl::Cancel { id: self.id() }),
                ..Outcome::default()
            },
        };
        outcome.previews = self.missing_previews();
        outcome
    }

    /// Gives the keys to the text input of this step.
    fn focus(&self) -> Outcome {
        Outcome {
            focus: Some(match self.step {
                Step::NewFolder(_) => self.folder_input_id(),
                _ => self.input_id(),
            }),
            ..Outcome::default()
        }
    }

    /// Reads a folder in the background. The list stays until the new one is ready.
    fn read(&mut self, folder: PathBuf, travel: Travel, input: Option<String>) -> Outcome {
        self.loads += 1;
        self.loading = Some(Loading {
            number: self.loads,
            folder: folder.clone(),
            travel,
            input,
            must_accept: false,
        });
        Outcome {
            load: Some((self.loads, folder)),
            ..self.focus()
        }
    }

    fn go(&mut self, folder: PathBuf) -> Outcome {
        self.step = Step::Select;
        self.read(folder, Travel::New, None)
    }

    fn loaded(&mut self, number: u64, result: Result<Vec<Entry>, String>) -> Outcome {
        // The user already went to a different folder.
        let Some(loading) = self.loading.take_if(|loading| loading.number == number) else {
            return Outcome::default();
        };
        let entries = match result {
            Ok(entries) => entries,
            Err(error) => {
                self.error = Some(error);
                return Outcome::default();
            }
        };
        self.error = None;
        self.entries = entries;
        let old = std::mem::replace(&mut self.folder, loading.folder);
        // The folder that the user comes from.
        let origin = (old.parent() == Some(&*self.folder)).then(|| old.clone());
        match loading.travel {
            Travel::Stay => {}
            Travel::New if old == self.folder => {}
            Travel::New => {
                self.back.push(old);
                self.forward.clear();
            }
            Travel::Back => {
                self.back.pop();
                self.forward.push(old);
            }
            Travel::Forward => {
                self.forward.pop();
                self.back.push(old);
            }
        }
        self.previews.clear();
        self.requested.clear();
        self.selected.clear();
        (self.current, self.anchor) = (None, None);
        match loading.input {
            Some(input) => self.input = input,
            // The name of the new file stays in all folders.
            None if !self.is_saving() => self.input.clear(),
            None => {}
        }
        self.arrange();
        self.select_first();
        if self.current.is_none() {
            self.current = origin.filter(|origin| self.position(origin).is_some());
        }
        self.scroll = 0.0;
        self.scroll_to_current();
        if loading.must_accept && (self.is_saving() || self.has_exact_name()) {
            return self.enter();
        }
        Outcome {
            scroll: Some(self.scroll),
            ..Outcome::default()
        }
    }

    /// Selects the entries for the list, and their order.
    fn arrange(&mut self) {
        let settings = &self.settings;
        let query = if self.is_saving() { "" } else { &*self.input };
        let filter = self.question.filter;
        let filter = filter.and_then(|index| self.question.filters.get(index));
        let check = filter.map(Check::new);
        let is_visible = |entry: &Entry| {
            // A search for ".name" also finds the hidden files.
            (settings.shows_hidden || !entry.is_hidden || query.starts_with('.'))
                && (entry.is_folder || check.as_ref().is_none_or(|check| check.allows(entry)))
        };
        let entries = self.entries.iter().enumerate();
        let mut shown: Vec<_> = entries
            .filter(|(_, entry)| is_visible(entry))
            .map(|(index, _)| index)
            .collect();
        shown.sort_by(|one, other| {
            let (one, other) = (&self.entries[*one], &self.entries[*other]);
            files::compare(one, other, settings.column, settings.is_reversed)
        });
        if !query.is_empty() {
            let names = shown
                .iter()
                .map(|index| (*index, &*self.entries[*index].name));
            shown = files::search(query, names);
            // The complete name is better than all other results.
            shown.sort_by_key(|index| self.entries[*index].name != query);
        }
        self.shown = shown;
        // The user must see everything that the app gets.
        let visible: HashSet<_> = self.rows().map(|entry| entry.path.clone()).collect();
        self.selected.retain(|path| visible.contains(path));
        self.current.take_if(|path| !visible.contains(path));
        self.anchor.take_if(|path| !visible.contains(path));
    }

    fn rows(&self) -> impl Iterator<Item = &Entry> {
        self.shown.iter().map(|index| &self.entries[*index])
    }

    fn position(&self, path: &Path) -> Option<usize> {
        self.rows().position(|entry| entry.path == path)
    }

    fn set_input(&mut self, text: String) -> Outcome {
        self.step = Step::Select;
        self.error = None;
        self.input = text;
        // A text with a slash is a path. The list goes to its folder, and the rest is the search.
        if let Some((folder, rest)) = self.input.rsplit_once('/') {
            let folder = self.resolve(&format!("{folder}/"));
            let rest = rest.to_owned();
            self.selected.clear();
            (self.current, self.anchor) = (None, None);
            return self.read(folder, Travel::New, Some(rest));
        }
        // The old text of a path must not come back.
        self.loading.take_if(|loading| loading.input.is_some());
        self.selected.clear();
        (self.current, self.anchor) = (None, None);
        self.arrange();
        self.select_first();
        self.scroll = 0.0;
        Outcome {
            scroll: Some(0.0),
            ..Outcome::default()
        }
    }

    /// The complete path of a text. A path without a slash at its start is in the open folder.
    fn resolve(&self, text: &str) -> PathBuf {
        let path = match text.strip_prefix("~/") {
            Some(rest) => self.home.join(rest),
            None => self.folder.join(text),
        };
        let mut clean = PathBuf::new();
        for part in path.components() {
            match part {
                std::path::Component::ParentDir => drop(clean.pop()),
                part => clean.push(part),
            }
        }
        clean
    }

    /// The first result of a search is ready for the Enter key.
    fn select_first(&mut self) {
        if self.is_saving() || self.input.is_empty() {
            return;
        }
        let first = self.rows().find(|entry| self.can_select(entry));
        if let Some(path) = first.map(|entry| entry.path.clone()) {
            self.select_only(path);
        }
    }

    fn select_only(&mut self, path: PathBuf) {
        self.selected = BTreeSet::from([path.clone()]);
        self.anchor = Some(path.clone());
        self.current = Some(path);
    }

    /// Selects all entries from the anchor to this one.
    fn select_to(&mut self, path: PathBuf) {
        let anchor = self.anchor.clone().unwrap_or_else(|| path.clone());
        let ends = self.position(&anchor).zip(self.position(&path));
        let Some((start, end)) = ends else {
            return;
        };
        let (start, end) = (start.min(end), start.max(end));
        let range = self.rows().skip(start).take(end - start + 1);
        let range = range.filter(|entry| self.can_select(entry));
        self.selected = range.map(|entry| entry.path.clone()).collect();
        self.anchor = Some(anchor);
        self.current = Some(path);
    }

    fn entry(&self, path: &Path) -> Option<&Entry> {
        self.entries.iter().find(|entry| entry.path == path)
    }

    fn click(&mut self, path: &Path) {
        self.step = Step::Select;
        self.error = None;
        let Some(entry) = self.entry(path).filter(|entry| self.can_select(entry)) else {
            return;
        };
        let (path, name, is_folder) = (entry.path.clone(), entry.name.clone(), entry.is_folder);
        if self.is_multiple() && self.modifiers.shift() {
            self.select_to(path);
        } else if self.is_multiple() && self.modifiers.command() {
            if !self.selected.remove(&path) {
                self.selected.insert(path.clone());
            }
            self.anchor = Some(path.clone());
            self.current = Some(path);
        } else {
            self.select_only(path);
        }
        if self.is_saving() && !is_folder {
            self.input = name;
        }
    }

    /// Opens a folder, or gives the file to the app.
    fn open(&mut self, path: &Path) -> Outcome {
        let Some(entry) = self.entry(path) else {
            return self.focus();
        };
        if entry.is_folder {
            let folder = entry.path.clone();
            return self.go(folder);
        }
        if self.wants_folder() {
            return self.focus();
        }
        self.click(path);
        self.accept()
    }

    fn press(&mut self, key: &Key, modifiers: Modifiers, repeat: bool) -> Outcome {
        if self.step != Step::Select {
            return match key {
                Key::Named(Named::Escape) => self.update(Message::Return),
                // The user can still hold the key that opened the question.
                Key::Named(Named::Enter) if !repeat => self.confirm(),
                _ => Outcome::default(),
            };
        }
        let letter = match key {
            Key::Character(letter) if modifiers.command() => letter.to_lowercase(),
            _ => String::new(),
        };
        match (key, &*letter) {
            (Key::Named(Named::ArrowUp), _) if modifiers.alt() => {
                let parent = self.folder.parent().map(Path::to_owned);
                parent.map_or_else(Outcome::default, |parent| self.go(parent))
            }
            (Key::Named(Named::ArrowLeft), _) if modifiers.alt() => self.update(Message::Back),
            (Key::Named(Named::ArrowRight), _) if modifiers.alt() => self.update(Message::Forward),
            (Key::Named(Named::ArrowDown), _) => self.step_by(1),
            (Key::Named(Named::ArrowUp), _) => self.step_by(-1),
            (Key::Named(Named::PageDown), _) => self.step_by(PAGE as isize),
            (Key::Named(Named::PageUp), _) => self.step_by(-(PAGE as isize)),
            (Key::Named(Named::Enter), _) if repeat => Outcome::default(),
            (Key::Named(Named::Enter), _) if modifiers.command() => self.accept(),
            (Key::Named(Named::Enter), _) => self.enter(),
            (Key::Named(Named::Escape), _) if self.is_saving() || self.input.is_empty() => {
                self.update(Message::Cancel)
            }
            (Key::Named(Named::Escape), _) => Outcome {
                focus: Some(self.input_id()),
                ..self.set_input(String::new())
            },
            (_, "h") => self.update(Message::ToggleHidden),
            (_, "r") => {
                let input = self.input.clone();
                self.read(self.folder.clone(), Travel::Stay, Some(input))
            }
            (_, "n") if modifiers.shift() => self.update(Message::NewFolder),
            // With a text in the field, this key selects the text.
            (_, "a") if self.is_multiple() && self.input.is_empty() => {
                let all = self.rows().filter(|entry| match self.wants_folder() {
                    true => entry.is_folder,
                    false => !entry.is_folder,
                });
                self.selected = all.map(|entry| entry.path.clone()).collect();
                Outcome::default()
            }
            _ => Outcome::default(),
        }
    }

    /// Whether the text is the complete name of the selected entry. The user did not see the list,
    /// so a similar name is not enough.
    fn has_exact_name(&self) -> bool {
        let current = self.current.as_deref().and_then(|path| self.entry(path));
        current.is_some_and(|entry| entry.name == self.input)
    }

    fn enter(&mut self) -> Outcome {
        if let Some(loading) = &mut self.loading {
            loading.must_accept = loading.input.is_some();
            return Outcome::default();
        }
        match self.current.clone() {
            Some(path) if self.entry(&path).is_some_and(|entry| entry.is_folder) => self.go(path),
            _ => self.accept(),
        }
    }

    /// Moves the current entry in the list.
    fn step_by(&mut self, distance: isize) -> Outcome {
        let rows: Vec<_> = self.rows().filter(|entry| self.can_select(entry)).collect();
        let Some(last) = rows.len().checked_sub(1) else {
            return Outcome::default();
        };
        let current = self.current.as_deref();
        let position = current.and_then(|path| rows.iter().position(|entry| entry.path == path));
        let position = match position {
            Some(position) => position.saturating_add_signed(distance).min(last),
            None if distance > 0 => 0,
            None => last,
        };
        let entry = rows[position];
        let (path, name, is_folder) = (entry.path.clone(), entry.name.clone(), entry.is_folder);
        if self.is_multiple() && self.modifiers.shift() {
            self.select_to(path);
        } else {
            self.select_only(path);
        }
        if self.is_saving() && !is_folder {
            self.input = name;
        }
        Outcome {
            scroll: self.scroll_to_current(),
            ..Outcome::default()
        }
    }

    /// The height of the visible part of the list. The other parts have a fixed height.
    fn list_height(&self) -> f32 {
        (self.size.height - 250.0).max(ROW)
    }

    /// The shortest movement of the list that makes the current entry visible.
    fn scroll_to_current(&mut self) -> Option<f32> {
        let top = self.position(self.current.as_deref()?)? as f32 * ROW;
        let new = self.scroll.min(top).max(top + ROW - self.list_height());
        if new == self.scroll {
            return None;
        }
        self.scroll = new;
        Some(new)
    }

    /// Gives the files to the app, or asks a question before that.
    fn accept(&mut self) -> Outcome {
        self.error = None;
        // The list shows the old folder until the new one is ready.
        if self.loading.is_some() {
            return self.focus();
        }
        if self.is_saving() {
            let name = self.input.trim();
            if matches!(name, "" | "." | "..") {
                return self.focus();
            }
            // The list goes to the folder of a path. This text stays only if there is no such folder.
            if name.contains('/') {
                self.error = Some("This folder does not exist".into());
                return self.focus();
            }
            let path = self.folder.join(name);
            return match path.symlink_metadata() {
                Ok(_) if path.is_dir() => self.go(path),
                Ok(_) => {
                    self.step = Step::Replace(path);
                    self.focus()
                }
                Err(_) => self.answer(&[path]),
            };
        }
        if matches!(self.question.task, FileTask::SaveAll { .. }) {
            let selected = self.selected.first().cloned();
            return self.answer(&[selected.unwrap_or_else(|| self.folder.clone())]);
        }
        if self.wants_folder() {
            let mut folders: Vec<_> = self.selected.iter().cloned().collect();
            if folders.is_empty() {
                folders.push(self.folder.clone());
            }
            return self.answer(&folders);
        }
        // The files have the same order as in the list.
        let selected = self
            .rows()
            .filter(|entry| self.selected.contains(&entry.path));
        let (folders, files): (Vec<_>, Vec<_>) = selected.partition(|entry| entry.is_folder);
        let files: Vec<_> = files.iter().map(|entry| entry.path.clone()).collect();
        match folders.first().map(|folder| folder.path.clone()) {
            _ if !files.is_empty() => self.answer(&files),
            Some(folder) => self.go(folder),
            None => self.focus(),
        }
    }

    fn answer(&self, paths: &[PathBuf]) -> Outcome {
        let extras = self.question.extras.iter();
        let extras = extras.map(|extra| (extra.id.clone(), extra.value.clone()));
        let answer = FileAnswer {
            urls: paths.iter().map(|path| file_url(path)).collect(),
            filter: self.question.filter,
            extras: extras.collect(),
        };
        Outcome {
            control: Some(FileControl::Answer {
                id: self.id(),
                answer,
            }),
            ..Outcome::default()
        }
    }

    fn confirm(&mut self) -> Outcome {
        match &self.step {
            Step::Select => self.accept(),
            Step::Replace(path) => {
                let path = path.clone();
                self.answer(&[path])
            }
            Step::NewFolder(name) => {
                let name = name.trim();
                if matches!(name, "" | "." | "..") || name.contains('/') {
                    self.error = Some("This name is not possible".into());
                    return self.focus();
                }
                let path = self.folder.join(name);
                match std::fs::create_dir(&path) {
                    Ok(()) => self.go(path),
                    Err(error) => {
                        self.error = Some(format!("Cannot create the folder: {error}"));
                        self.focus()
                    }
                }
            }
        }
    }

    /// The rows that are visible, and some rows around them.
    fn visible(&self) -> std::ops::Range<usize> {
        let start = (self.scroll - self.size.height).max(0.0) / ROW;
        let end = (self.scroll + 2.0 * self.size.height) / ROW;
        let end = (end as usize).min(self.shown.len());
        (start as usize).min(end)..end
    }

    /// The visible pictures that have no small version.
    fn missing_previews(&mut self) -> Vec<PathBuf> {
        let visible = self.visible();
        let rows = self.rows().skip(visible.start).take(visible.len());
        let pictures = rows.filter(|entry| {
            matches!(&*entry.kind, "image/png" | "image/jpeg" | "image/webp")
                && !self.requested.contains(&entry.path)
        });
        let missing: Vec<_> = pictures.map(|entry| entry.path.clone()).collect();
        self.requested.extend(missing.iter().cloned());
        missing
    }
}

/// Reads a small version of a picture. This can take some time.
pub fn preview(path: &Path) -> Option<image::Handle> {
    let picture = images::read(path).ok()?;
    let picture = picture.thumbnail(PREVIEW, PREVIEW).into_rgba8();
    let (width, height) = picture.dimensions();
    Some(image::Handle::from_rgba(width, height, picture.into_raw()))
}

/// An option of a menu.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Item<T> {
    value: T,
    name: String,
}

impl<T> fmt::Display for Item<T> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.name)
    }
}

// The view.
impl Chooser {
    pub fn view(&self, theme: Theme) -> Element<'_, Message> {
        let accept = match (&self.question.accept, &self.question.task) {
            (Some(label), _) => label,
            (None, FileTask::Open { .. }) => "Open",
            (None, FileTask::OpenFolder { .. }) => "Select",
            (None, FileTask::Save { .. } | FileTask::SaveAll { .. }) => "Save",
        };
        let title = text(self.title())
            .size(16)
            .font(BOLD)
            .wrapping(text::Wrapping::None);
        let header = row![
            choice("Cancel", Message::Cancel, theme.label),
            container(title).center_x(Length::Fill).clip(true),
            choice(accept, Message::Accept, theme.accent),
        ]
        .spacing(12)
        .align_y(Alignment::Center);
        let hint = match self.is_saving() {
            true => "Name",
            false => "Search in this folder, or type a path",
        };
        let input = text_input(hint, &self.input)
            .id(self.input_id())
            .on_input(Message::Input)
            .size(15)
            .padding([8, 14])
            .style(move |_, _| input_style(theme, 1.0));
        let main = column![
            self.view_path(theme),
            input,
            self.view_columns(theme),
            self.view_list(theme),
        ]
        .push(self.view_footer(theme))
        .spacing(10);
        let body = row![self.view_places(theme), main].spacing(16);
        container(column![header, body].spacing(14))
            .width(Length::Fill)
            .height(Length::Fill)
            .padding(16)
            .style(move |_| container::Style {
                text_color: Some(theme.label),
                // The compositor blurs only the things behind the panels, so this is opaque.
                background: Some(theme.ground.into()),
                ..Default::default()
            })
            .into()
    }

    fn view_places(&self, theme: Theme) -> Element<'_, Message> {
        let groups = self.places.iter().map(|group| {
            let places = group.iter().map(|place| {
                let is_open = place.path == self.folder;
                let color = if is_open { theme.accent } else { theme.label };
                let content = row![
                    place.icon.view(17.0, color),
                    text(&place.name)
                        .size(14)
                        .color(color)
                        .wrapping(text::Wrapping::None),
                ]
                .spacing(10)
                .align_y(Alignment::Center);
                button(container(content).width(Length::Fill).clip(true))
                    .padding([7, 10])
                    .on_press(Message::Go(place.path.clone()))
                    .style(move |_, status| flat(status, is_open, theme))
                    .into()
            });
            column(places).spacing(2).into()
        });
        let groups = column(groups).spacing(14).padding(Padding::ZERO.right(6));
        slim(scrollable(groups), theme)
            .width(SIDEBAR)
            .height(Length::Fill)
            .into()
    }

    /// The buttons for the folders above the open one.
    fn view_path(&self, theme: Theme) -> Element<'_, Message> {
        let tool = |icon: Icon, message: Option<Message>| {
            let color = match message {
                Some(_) => theme.label,
                None => theme.label.scale_alpha(0.3),
            };
            button(icon.view(17.0, color))
                .padding(7)
                .on_press_maybe(message)
                .style(move |_, status| flat(status, false, theme))
        };
        let mut folders: Vec<_> = self.folder.ancestors().collect();
        // The path in the home directory starts there.
        if let Some(home) = folders.iter().position(|folder| *folder == self.home) {
            folders.truncate(home + 1);
        }
        let last = folders.len() - 1;
        let crumbs = folders
            .into_iter()
            .rev()
            .enumerate()
            .map(|(index, folder)| {
                let name = match folder {
                    folder if folder == self.home => "Home".into(),
                    folder => files::name(folder),
                };
                let color = match index == last {
                    true => theme.label,
                    false => theme.label_dim,
                };
                button(
                    text(name)
                        .size(14)
                        .color(color)
                        .wrapping(text::Wrapping::None),
                )
                .padding([6, 8])
                .on_press(Message::Go(folder.to_owned()))
                .style(move |_, status| flat(status, false, theme))
                .into()
            });
        // A long path shows its end.
        let crumbs = scrollable(row(crumbs).spacing(2))
            .direction(scrollable::Direction::Horizontal(
                scrollable::Scrollbar::new().width(0).scroller_width(0),
            ))
            .anchor_right()
            .width(Length::Shrink);
        let hidden = match self.settings.shows_hidden {
            true => Icon::Visible,
            false => Icon::Hidden,
        };
        let parent = self.folder.parent().map(Path::to_owned);
        row![
            tool(Icon::Back, (!self.back.is_empty()).then_some(Message::Back)),
            tool(
                Icon::Open,
                (!self.forward.is_empty()).then_some(Message::Forward)
            ),
            tool(Icon::Up, parent.map(Message::Go)),
            container(crumbs).width(Length::Fill).clip(true),
            tool(hidden, Some(Message::ToggleHidden)),
            tool(Icon::NewFolder, Some(Message::NewFolder)),
        ]
        .spacing(2)
        .align_y(Alignment::Center)
        .into()
    }

    fn view_columns(&self, theme: Theme) -> Element<'_, Message> {
        let head = |name: &'static str, column| {
            let is_used = self.settings.column == column;
            let arrow = is_used.then(|| {
                let icon = match self.settings.is_reversed {
                    true => Icon::Down,
                    false => Icon::Up,
                };
                icon.view(11.0, theme.label_dim)
            });
            let content = row![text(name).size(12).color(theme.label_dim)].push(arrow);
            mouse_area(content.spacing(5).align_y(Alignment::Center))
                .on_press(Message::Sort(column))
                .interaction(iced::mouse::Interaction::Pointer)
        };
        row![
            container(head("Name", Column::Name)).width(Length::Fill),
            container(head("Size", Column::Size)).width(SIZE_WIDTH),
            container(head("Modified", Column::Modified)).width(DATE_WIDTH),
        ]
        .spacing(10)
        .padding(Padding::ZERO.left(12.0).right(12.0 + BAR))
        .into()
    }

    fn view_list(&self, theme: Theme) -> Element<'_, Message> {
        if self.shown.is_empty() {
            let content = match (&self.loading, self.entries.is_empty()) {
                (Some(_), true) => "",
                (None, true) => "This folder is empty",
                _ => "No results",
            };
            return container(text(content).size(15).color(theme.label_dim))
                .center(Length::Fill)
                .into();
        }
        // Only the visible rows are widgets, because a folder can have thousands of files.
        let visible = self.visible();
        let above = visible.start as f32 * ROW;
        let below = (self.shown.len() - visible.end) as f32 * ROW;
        let now = Local::now();
        let rows = self.rows().skip(visible.start).take(visible.len());
        let rows = rows.map(|entry| self.view_entry(entry, now, theme));
        let rows = column![Space::new().height(above)]
            .extend(rows)
            .push(Space::new().height(below));
        // The bar must not cover the rows.
        let rows = rows.padding(Padding::ZERO.right(BAR));
        slim(scrollable(rows), theme)
            .id(self.list_id())
            .width(Length::Fill)
            .height(Length::Fill)
            .on_scroll(|view| Message::Scrolled(view.absolute_offset().y))
            .into()
    }

    fn view_entry<'a>(
        &'a self,
        entry: &'a Entry,
        now: chrono::DateTime<Local>,
        theme: Theme,
    ) -> Element<'a, Message> {
        let is_selected = self.selected.contains(&entry.path);
        let is_current = self.current.as_ref() == Some(&entry.path);
        let (ink, faint) = match (is_selected, self.can_select(entry)) {
            (true, _) => (theme.on_accent, theme.on_accent.scale_alpha(0.8)),
            (false, true) => (theme.label, theme.label_dim),
            (false, false) => (theme.label.scale_alpha(0.4), theme.label.scale_alpha(0.3)),
        };
        let icon: Element<'_, Message> = match (self.previews.get(&entry.path), &entry.icon) {
            (Some(preview), _) => image(preview.clone())
                .content_fit(ContentFit::Contain)
                .width(ICON)
                .height(ICON)
                .into(),
            (None, Some(icon)) => picture(icon, ICON, Color { a: ink.a, ..ink }),
            (None, None) if entry.is_folder => Icon::Folder.view(ICON, ink).into(),
            (None, None) => Icon::File.view(ICON, ink).into(),
        };
        let small = |content: String, width: f32| {
            let content = text(content).size(13).color(faint);
            container(content.wrapping(text::Wrapping::None)).width(width)
        };
        let size = match entry.is_folder {
            true => String::new(),
            false => files::size(entry.size),
        };
        let date = entry.modified.map(|time| files::date(time, now));
        let name = text(&entry.name)
            .size(14)
            .color(ink)
            .wrapping(text::Wrapping::None);
        let content = row![
            icon,
            container(name).width(Length::Fill).clip(true),
            small(size, SIZE_WIDTH),
            small(date.unwrap_or_default(), DATE_WIDTH),
        ]
        .spacing(10)
        .align_y(Alignment::Center);
        let content = container(content)
            .height(ROW)
            .padding(Padding::ZERO.left(12.0).right(12.0))
            .align_y(Alignment::Center)
            .style(move |_| container::Style {
                background: is_selected.then(|| theme.accent.into()),
                border: Border {
                    color: match is_current && !is_selected {
                        true => theme.accent,
                        false => Color::TRANSPARENT,
                    },
                    width: 1.0,
                    radius: 10.0.into(),
                },
                ..Default::default()
            });
        mouse_area(content)
            .on_press(Message::Click(entry.path.clone()))
            .on_double_click(Message::DoubleClick(entry.path.clone()))
            .into()
    }

    /// The question of the step, or the options of the app.
    fn view_footer(&self, theme: Theme) -> Option<Element<'_, Message>> {
        let error = self.error.as_ref();
        let error = error.map(|error| text(error).size(13).color(theme.red));
        match &self.step {
            Step::Replace(path) => {
                let question = format!("“{}” already exists. Replace it?", files::name(path));
                let content = row![
                    text(question).size(14).width(Length::Fill),
                    choice("Keep", Message::Return, theme.label),
                    choice("Replace", Message::Confirm, theme.red),
                ];
                Some(content.spacing(8).align_y(Alignment::Center).into())
            }
            Step::NewFolder(name) => {
                let input = text_input("Name of the new folder", name)
                    .id(self.folder_input_id())
                    .on_input(Message::FolderName)
                    .size(14)
                    .padding([7, 12])
                    .style(move |_, _| input_style(theme, 1.0));
                let content = row![
                    input,
                    choice("Cancel", Message::Return, theme.label),
                    choice("Create", Message::Confirm, theme.accent),
                ];
                let content = content.spacing(8).align_y(Alignment::Center);
                Some(column![].push(error).push(content).spacing(6).into())
            }
            Step::Select => {
                let filters = self.view_filters(theme);
                let extras = self.question.extras.iter().enumerate();
                let extras: Vec<_> = extras
                    .map(|(index, extra)| view_extra(index, extra, theme))
                    .collect();
                let count = self.selected.len();
                let status = (count > 1).then(|| {
                    let content = text(format!("{count} selected")).size(13);
                    content.color(theme.label_dim)
                });
                if error.is_none() && status.is_none() && filters.is_none() && extras.is_empty() {
                    return None;
                }
                let content = row(extras)
                    .push(error)
                    .push(status)
                    .push(Space::new().width(Length::Fill))
                    .push(filters);
                Some(content.spacing(14).align_y(Alignment::Center).into())
            }
        }
    }

    fn view_filters(&self, theme: Theme) -> Option<Element<'_, Message>> {
        let filters = self.question.filters.iter().enumerate();
        let items: Vec<_> = filters
            .map(|(value, filter)| Item {
                value,
                name: filter.name.clone(),
            })
            .collect();
        let selected = items.get(self.question.filter?).cloned();
        Some(menu(
            items,
            selected,
            |item| Message::Filter(item.value),
            theme,
        ))
    }
}

const SIZE_WIDTH: f32 = 84.0;
const DATE_WIDTH: f32 = 96.0;

fn view_extra(index: usize, extra: &Extra, theme: Theme) -> Element<'_, Message> {
    if extra.options.is_empty() {
        return checkbox(extra.value == "true")
            .label(&extra.label)
            .on_toggle(move |on| Message::Extra(index, on.to_string()))
            .text_size(14)
            .style(move |_, status| {
                let is_on = matches!(
                    status,
                    checkbox::Status::Active { is_checked: true }
                        | checkbox::Status::Hovered { is_checked: true }
                );
                checkbox::Style {
                    background: if is_on { theme.accent } else { theme.fill }.into(),
                    icon_color: theme.on_accent,
                    border: Border {
                        color: theme.rim,
                        width: 1.0,
                        radius: 5.0.into(),
                    },
                    text_color: Some(theme.label),
                }
            })
            .into();
    }
    let items: Vec<_> = extra
        .options
        .iter()
        .map(|(value, name)| Item {
            value: value.clone(),
            name: name.clone(),
        })
        .collect();
    let selected = items.iter().find(|item| item.value == extra.value).cloned();
    let list = menu(
        items,
        selected,
        move |item| Message::Extra(index, item.value),
        theme,
    );
    row![text(&extra.label).size(14), list]
        .spacing(8)
        .align_y(Alignment::Center)
        .into()
}

fn menu<'a, T: Clone + PartialEq + 'a>(
    items: Vec<Item<T>>,
    selected: Option<Item<T>>,
    message: impl Fn(Item<T>) -> Message + 'a,
    theme: Theme,
) -> Element<'a, Message> {
    let border = Border {
        color: theme.rim,
        width: 1.0,
        radius: 12.0.into(),
    };
    pick_list(items, selected, message)
        .text_size(14)
        .padding([7, 12])
        .style(move |_, _| pick_list::Style {
            text_color: theme.label,
            placeholder_color: theme.label_dim,
            handle_color: theme.label_dim,
            background: theme.fill.into(),
            border,
        })
        .menu_style(move |_| iced::overlay::menu::Style {
            background: theme.ground.into(),
            border,
            text_color: theme.label,
            selected_text_color: theme.on_accent,
            selected_background: theme.accent.into(),
            shadow: Default::default(),
        })
        .into()
}

fn slim<'a>(
    list: scrollable::Scrollable<'a, Message>,
    theme: Theme,
) -> scrollable::Scrollable<'a, Message> {
    let bar = scrollable::Scrollbar::new().width(4).scroller_width(4);
    list.direction(scrollable::Direction::Vertical(bar))
        .style(move |_, _| scrollbar(theme))
}

fn flat(status: button::Status, is_on: bool, theme: Theme) -> button::Style {
    let is_hovered = matches!(status, button::Status::Hovered | button::Status::Pressed);
    button::Style {
        background: (is_hovered || is_on).then(|| theme.fill.into()),
        text_color: theme.label,
        border: Border {
            radius: 10.0.into(),
            ..Default::default()
        },
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::system::images::local_file;
    use crate::system::portal::{Filter, Rule};

    fn question(task: FileTask, folder: &Path) -> FileQuestion {
        FileQuestion {
            id: 7,
            parent: String::new(),
            title: String::new(),
            accept: None,
            task,
            filters: Vec::new(),
            filter: None,
            folder: Some(folder.to_owned()),
            extras: Vec::new(),
        }
    }

    /// A folder with files, and the open dialog.
    fn start(task: FileTask) -> (tempfile::TempDir, Chooser) {
        let dir = tempfile::tempdir().unwrap();
        for name in ["a.txt", "b.png", "c.txt", ".hidden"] {
            std::fs::write(dir.path().join(name), "text").unwrap();
        }
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        std::fs::write(dir.path().join("sub/inner.txt"), "").unwrap();
        let question = question(task, dir.path());
        let (mut chooser, outcome) = Chooser::new(Id::unique(), question, Settings::default());
        finish(&mut chooser, outcome);
        (dir, chooser)
    }

    /// Reads the folder that the dialog wants.
    fn finish(chooser: &mut Chooser, outcome: Outcome) -> Outcome {
        match outcome.load {
            Some((number, folder)) => {
                let result = files::list(&folder).map_err(|error| format!("{error:#}"));
                chooser.update(Message::Loaded(number, result))
            }
            None => outcome,
        }
    }

    fn send(chooser: &mut Chooser, message: Message) -> Outcome {
        let outcome = chooser.update(message);
        finish(chooser, outcome)
    }

    fn press(chooser: &mut Chooser, key: Named, modifiers: Modifiers) -> Outcome {
        let message = Message::Key {
            key: Key::Named(key),
            modifiers,
            repeat: false,
        };
        send(chooser, message)
    }

    fn names(chooser: &Chooser) -> Vec<&str> {
        chooser.rows().map(|entry| &*entry.name).collect()
    }

    /// The files of an answer, relative to the folder.
    fn files(outcome: Outcome, dir: &tempfile::TempDir) -> Vec<String> {
        let Some(FileControl::Answer { id: 7, answer }) = outcome.control else {
            panic!("no answer: {outcome:?}");
        };
        let files = answer.urls.iter().map(|url| {
            let path = local_file(url).unwrap();
            let path = path.strip_prefix(dir.path()).unwrap();
            path.to_str().unwrap().to_owned()
        });
        files.collect()
    }

    const NONE: Modifiers = Modifiers::empty();

    #[test]
    fn the_keys_open_a_file() {
        let (dir, mut chooser) = start(FileTask::Open { multiple: false });
        assert_eq!(names(&chooser), ["sub", "a.txt", "b.png", "c.txt"]);
        press(&mut chooser, Named::ArrowDown, NONE);
        press(&mut chooser, Named::Enter, NONE);
        assert_eq!(names(&chooser), ["inner.txt"]);
        press(&mut chooser, Named::ArrowUp, Modifiers::ALT);
        // The dialog shows where the user comes from.
        assert_eq!(chooser.current, Some(dir.path().join("sub")));
        press(&mut chooser, Named::ArrowDown, NONE);
        // One file is the limit.
        press(&mut chooser, Named::ArrowDown, Modifiers::SHIFT);
        let outcome = press(&mut chooser, Named::Enter, NONE);
        assert_eq!(files(outcome, &dir), ["b.png"]);
        let outcome = press(&mut chooser, Named::Escape, NONE);
        assert_eq!(outcome.control, Some(FileControl::Cancel { id: 7 }));
    }

    #[test]
    fn the_search_selects_the_first_result() {
        let (dir, mut chooser) = start(FileTask::Open { multiple: false });
        send(&mut chooser, Message::Input("ct".into()));
        assert_eq!(names(&chooser), ["c.txt"]);
        let outcome = press(&mut chooser, Named::Enter, NONE);
        assert_eq!(files(outcome, &dir), ["c.txt"]);
        press(&mut chooser, Named::Escape, NONE);
        assert_eq!(names(&chooser).len(), 4);
        // Nothing is selected now, so the app gets nothing.
        assert_eq!(press(&mut chooser, Named::Enter, NONE).control, None);
        send(&mut chooser, Message::Input(".h".into()));
        assert_eq!(names(&chooser), [".hidden"]);
    }

    #[test]
    fn a_path_goes_to_its_folder() {
        let (dir, mut chooser) = start(FileTask::Open { multiple: false });
        send(&mut chooser, Message::Input("sub/".into()));
        assert_eq!((names(&chooser), &*chooser.input), (vec!["inner.txt"], ""));
        send(&mut chooser, Message::Input("../b.p".into()));
        assert_eq!((names(&chooser), &*chooser.input), (vec!["b.png"], "b.p"));
        let path = dir.path().join("sub/inner.txt");
        send(&mut chooser, Message::Input(path.to_str().unwrap().into()));
        let outcome = press(&mut chooser, Named::Enter, NONE);
        assert_eq!(files(outcome, &dir), ["sub/inner.txt"]);
        // A folder that does not exist changes nothing.
        send(&mut chooser, Message::Input("nothing/a".into()));
        assert!(chooser.error.is_some());
        assert_eq!(chooser.folder, dir.path().join("sub"));
        send(&mut chooser, Message::Back);
        assert_eq!(chooser.folder, dir.path());
    }

    #[test]
    fn a_fast_enter_key_waits_for_the_folder() {
        let enter = || Message::Key {
            key: Key::Named(Named::Enter),
            modifiers: NONE,
            repeat: false,
        };
        let fast = |chooser: &mut Chooser, text: &str| {
            let load = chooser.update(Message::Input(text.into()));
            assert_eq!(chooser.update(enter()).control, None);
            finish(chooser, load)
        };
        let (dir, mut chooser) = start(FileTask::Open { multiple: false });
        let outcome = fast(&mut chooser, "sub/inner.txt");
        assert_eq!(files(outcome, &dir), ["sub/inner.txt"]);
        // A similar name is not enough.
        assert_eq!(fast(&mut chooser, "../a.tx").control, None);
        assert_eq!(names(&chooser), ["a.txt"]);
        let (dir, mut chooser) = start(FileTask::Save { name: "x".into() });
        let outcome = fast(&mut chooser, "sub/new.md");
        assert_eq!(files(outcome, &dir), ["sub/new.md"]);
    }

    #[test]
    fn an_old_folder_does_not_replace_a_new_one() {
        let (dir, mut chooser) = start(FileTask::Open { multiple: false });
        let old = chooser.update(Message::Go(dir.path().join("sub")));
        let new = chooser.update(Message::Go("/".into()));
        finish(&mut chooser, new);
        finish(&mut chooser, old);
        assert_eq!(chooser.folder, Path::new("/"));
    }

    #[test]
    fn the_user_can_select_more_files() {
        let (dir, mut chooser) = start(FileTask::Open { multiple: true });
        let click = |chooser: &mut Chooser, name: &str, modifiers| {
            send(chooser, Message::Modifiers(modifiers));
            send(chooser, Message::Click(dir.path().join(name)));
        };
        click(&mut chooser, "a.txt", NONE);
        click(&mut chooser, "c.txt", Modifiers::SHIFT);
        assert_eq!(files(chooser.accept(), &dir), ["a.txt", "b.png", "c.txt"]);
        click(&mut chooser, "b.png", Modifiers::CTRL);
        assert_eq!(files(chooser.accept(), &dir), ["a.txt", "c.txt"]);
        // The app does not get a file that the user cannot see.
        chooser.question.filters = vec![Filter {
            name: "A".into(),
            rules: vec![Rule::Name("a*".into())],
        }];
        send(&mut chooser, Message::Filter(0));
        assert_eq!(names(&chooser), ["sub", "a.txt"]);
        assert_eq!(files(chooser.accept(), &dir), ["a.txt"]);
    }

    #[test]
    fn a_folder_can_be_the_result() {
        let (dir, mut chooser) = start(FileTask::OpenFolder { multiple: false });
        assert_eq!(files(chooser.accept(), &dir), [""]);
        send(&mut chooser, Message::Click(dir.path().join("a.txt")));
        assert_eq!(files(chooser.accept(), &dir), [""]);
        press(&mut chooser, Named::ArrowDown, NONE);
        let outcome = press(&mut chooser, Named::Enter, Modifiers::CTRL);
        assert_eq!(files(outcome, &dir), ["sub"]);
        press(&mut chooser, Named::Enter, NONE);
        let outcome = press(&mut chooser, Named::Enter, NONE);
        assert_eq!(files(outcome, &dir), ["sub"]);
    }

    #[test]
    fn a_new_file_does_not_replace_an_old_one_without_a_question() {
        let (dir, mut chooser) = start(FileTask::Save {
            name: "new.txt".into(),
        });
        assert_eq!(chooser.opened().select, Some(3));
        let outcome = press(&mut chooser, Named::Enter, NONE);
        assert_eq!(files(outcome, &dir), ["new.txt"]);
        send(&mut chooser, Message::Input("a.txt".into()));
        assert_eq!(names(&chooser).len(), 4);
        assert_eq!(press(&mut chooser, Named::Enter, NONE).control, None);
        // The user still holds the key.
        let repeat = Message::Key {
            key: Key::Named(Named::Enter),
            modifiers: NONE,
            repeat: true,
        };
        assert_eq!(send(&mut chooser, repeat).control, None);
        press(&mut chooser, Named::Escape, NONE);
        assert_eq!(chooser.step, Step::Select);
        press(&mut chooser, Named::Enter, NONE);
        let outcome = press(&mut chooser, Named::Enter, NONE);
        assert_eq!(files(outcome, &dir), ["a.txt"]);
        // The name stays when the user goes to a different folder.
        press(&mut chooser, Named::Escape, NONE);
        send(&mut chooser, Message::Go(dir.path().join("sub")));
        let outcome = press(&mut chooser, Named::Enter, NONE);
        assert_eq!(files(outcome, &dir), ["sub/a.txt"]);
    }

    #[test]
    fn makes_a_new_folder() {
        let (dir, mut chooser) = start(FileTask::Save { name: "x".into() });
        send(&mut chooser, Message::NewFolder);
        send(&mut chooser, Message::FolderName("a/b".into()));
        press(&mut chooser, Named::Enter, NONE);
        assert!(chooser.error.is_some());
        send(&mut chooser, Message::FolderName("sub".into()));
        press(&mut chooser, Named::Enter, NONE);
        assert!(chooser.error.is_some());
        send(&mut chooser, Message::FolderName("new".into()));
        press(&mut chooser, Named::Enter, NONE);
        assert_eq!(chooser.folder, dir.path().join("new"));
        let outcome = press(&mut chooser, Named::Enter, NONE);
        assert_eq!(files(outcome, &dir), ["new/x"]);
    }

    #[test]
    fn a_long_list_has_few_rows() {
        let (_dir, mut chooser) = start(FileTask::Open { multiple: false });
        let entry = chooser.entries[0].clone();
        chooser.entries = (0..5000)
            .map(|index| Entry {
                path: format!("/{index}").into(),
                name: index.to_string(),
                ..entry.clone()
            })
            .collect();
        chooser.arrange();
        let outcome = press(&mut chooser, Named::ArrowUp, NONE);
        assert_eq!(chooser.current, Some("/4999".into()));
        let visible = chooser.visible();
        assert!(visible.contains(&4999) && visible.len() < 60);
        assert_eq!(outcome.scroll, Some(5000.0 * ROW - chooser.list_height()));
    }
}
