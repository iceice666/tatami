//! Reads the folders for the file chooser: the files, their types, and the places in the sidebar.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::fs;
use std::io::Read;
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::SystemTime;

use anyhow::{Context, Result};
use chrono::{DateTime, Datelike, Local};
use glob::{MatchOptions, Pattern};
use nucleo_matcher::pattern::{CaseMatching, Normalization, Pattern as Query};
use nucleo_matcher::{Config, Matcher, Utf32Str};

use super::icons::Icon;
use crate::apps;
use crate::system::images::local_file;
use crate::system::portal::{Filter, Rule};

const FOLDER: &str = "inode/directory";
const UNKNOWN: &str = "application/octet-stream";
const TEXT: &str = "text/plain";
/// The number of bytes that show whether a file without a known ending is a text.
const SAMPLE: usize = 512;

#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub path: PathBuf,
    pub name: String,
    pub is_folder: bool,
    pub is_hidden: bool,
    pub size: u64,
    pub modified: Option<SystemTime>,
    /// The MIME type.
    pub kind: String,
    pub icon: Option<PathBuf>,
}

/// Reads a folder. This can take some time. The order of the files is random.
pub fn list(folder: &Path) -> Result<Vec<Entry>> {
    let files = fs::read_dir(folder).with_context(|| format!("Cannot open {}", folder.display()));
    let mut icons = HashMap::new();
    let entries = files?.filter_map(Result::ok).map(|file| {
        let path = file.path();
        // A link has the type of its target. The target possibly does not exist.
        let data = fs::metadata(&path).or_else(|_| file.metadata()).ok();
        let name = file.file_name().to_string_lossy().into_owned();
        let is_folder = data.as_ref().is_some_and(fs::Metadata::is_dir);
        let is_file = data.as_ref().is_some_and(fs::Metadata::is_file);
        let kind = match is_folder {
            true => FOLDER.to_owned(),
            false => TYPES.of(&name).unwrap_or_else(|| match is_file {
                true => guess(&path).to_owned(),
                false => UNKNOWN.to_owned(),
            }),
        };
        let icon = icons.entry(kind.clone()).or_insert_with(|| icon(&kind));
        Entry {
            is_hidden: name.starts_with('.'),
            size: data.as_ref().map_or(0, fs::Metadata::len),
            modified: data.and_then(|data| data.modified().ok()),
            icon: icon.clone(),
            path,
            name,
            is_folder,
            kind,
        }
    });
    Ok(entries.collect())
}

fn icon(kind: &str) -> Option<PathBuf> {
    if kind == FOLDER {
        return apps::icon("folder");
    }
    let (group, _) = kind.split_once('/')?;
    let names = [
        kind.replace('/', "-"),
        format!("{group}-x-generic"),
        "text-x-generic".into(),
    ];
    names.iter().find_map(|name| apps::icon(name))
}

/// The type of a file whose name does not show it.
fn guess(path: &Path) -> &'static str {
    let mut sample = Vec::new();
    let read = fs::File::open(path).and_then(|file| {
        let mut file = file.take(SAMPLE as u64);
        file.read_to_end(&mut sample)
    });
    let is_text = !sample.contains(&0)
        && match std::str::from_utf8(&sample) {
            Ok(_) => true,
            // The sample can end in the middle of a letter.
            Err(error) => error.error_len().is_none(),
        };
    if read.is_ok() && is_text {
        TEXT
    } else {
        UNKNOWN
    }
}

/// The types of files that the system knows.
static TYPES: LazyLock<Types> = LazyLock::new(|| {
    let mut types = Types::default();
    for dir in data_dirs() {
        let read = |name| fs::read_to_string(dir.join("mime").join(name)).unwrap_or_default();
        types.add(&read("globs2"), &read("subclasses"), &read("aliases"));
    }
    types
});

/// The directories for data, with the most important one first.
fn data_dirs() -> Vec<PathBuf> {
    let own = std::env::var_os("XDG_DATA_HOME").map(PathBuf::from);
    let own = own.or_else(|| Some(std::env::home_dir()?.join(".local/share")));
    let system = std::env::var_os("XDG_DATA_DIRS").filter(|dirs| !dirs.is_empty());
    let system = system.unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    own.into_iter()
        .chain(std::env::split_paths(&system))
        .collect()
}

#[derive(Default)]
struct Types {
    /// The types of complete names, for example `makefile`.
    names: HashMap<String, String>,
    /// The types of endings, for example `tar.gz`, with their weights.
    endings: HashMap<String, (u32, String)>,
    patterns: Vec<(Pattern, String)>,
    /// The more general types of a type.
    parents: HashMap<String, Vec<String>>,
    aliases: HashMap<String, String>,
}

impl Types {
    /// Adds the files of `shared-mime-info`.
    fn add(&mut self, globs: &str, subclasses: &str, aliases: &str) {
        for line in globs.lines().filter(|line| !line.starts_with('#')) {
            let mut fields = line.split(':');
            let weight = fields.next().and_then(|weight| weight.parse().ok());
            let (Some(weight), Some(kind), Some(glob)) = (weight, fields.next(), fields.next())
            else {
                continue;
            };
            let glob = glob.to_lowercase();
            let is_plain = |text: &str| !text.contains(['*', '?', '[']);
            if let Some(ending) = glob.strip_prefix("*.").filter(|ending| is_plain(ending)) {
                let old = self.endings.get(ending);
                if old.is_none_or(|(old, _)| *old < weight) {
                    self.endings.insert(ending.into(), (weight, kind.into()));
                }
            } else if is_plain(&glob) {
                self.names.entry(glob).or_insert_with(|| kind.into());
            } else if let Ok(pattern) = Pattern::new(&glob) {
                self.patterns.push((pattern, kind.into()));
            }
        }
        for (child, parent) in subclasses.lines().filter_map(|line| line.split_once(' ')) {
            let parents = self.parents.entry(child.into()).or_default();
            parents.push(parent.into());
        }
        for (alias, kind) in aliases.lines().filter_map(|line| line.split_once(' ')) {
            self.aliases.insert(alias.into(), kind.into());
        }
    }

    fn of(&self, name: &str) -> Option<String> {
        let name = name.to_lowercase();
        if let Some(kind) = self.names.get(&name) {
            return Some(kind.clone());
        }
        // The longest ending comes first.
        let endings = name.match_indices('.').map(|(dot, _)| &name[dot + 1..]);
        let mut kinds = endings.filter_map(|ending| self.endings.get(ending));
        if let Some((_, kind)) = kinds.next() {
            return Some(kind.clone());
        }
        let mut patterns = self.patterns.iter();
        let found = patterns.find(|(pattern, _)| pattern.matches(&name));
        found.map(|(_, kind)| kind.clone())
    }

    /// Whether a type is the wanted type, or a special form of it.
    fn is_a(&self, kind: &str, wanted: &str) -> bool {
        let real = |kind: &str| self.aliases.get(kind).map_or(kind, |kind| kind).to_owned();
        let wanted = real(wanted);
        let group = wanted
            .strip_suffix('*')
            .filter(|group| group.ends_with('/'));
        if matches!(&*wanted, UNKNOWN | "*/*" | "*") {
            return true;
        }
        let mut open = vec![real(kind)];
        let mut seen = HashSet::new();
        while let Some(kind) = open.pop() {
            if kind == wanted
                || group.is_some_and(|group| kind.starts_with(group))
                || wanted == TEXT && kind.starts_with("text/")
            {
                return true;
            }
            // The files of the system can have a circle of types.
            if seen.insert(kind.clone()) {
                open.extend(self.parents.get(&kind).into_iter().flatten().cloned());
            }
        }
        false
    }
}

/// Finds out quickly whether a file belongs to a filter.
pub struct Check {
    patterns: Vec<Pattern>,
    kinds: Vec<String>,
}

impl Check {
    pub fn new(filter: &Filter) -> Self {
        let mut check = Self {
            patterns: Vec::new(),
            kinds: Vec::new(),
        };
        for rule in &filter.rules {
            match rule {
                // Chromium means all files, also the ones without a dot.
                Rule::Name(glob) if glob == "*.*" => check.patterns.extend(Pattern::new("*")),
                Rule::Name(glob) => check.patterns.extend(Pattern::new(glob)),
                Rule::Kind(kind) => check.kinds.push(kind.clone()),
            }
        }
        check
    }

    pub fn allows(&self, entry: &Entry) -> bool {
        // Many cameras write `.JPG`, but most apps ask only for `*.jpg`.
        let options = MatchOptions {
            case_sensitive: false,
            ..MatchOptions::new()
        };
        let mut patterns = self.patterns.iter();
        patterns.any(|pattern| pattern.matches_with(&entry.name, options))
            || self.kinds.iter().any(|kind| TYPES.is_a(&entry.kind, kind))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Column {
    #[default]
    Name,
    Size,
    Modified,
}

/// Folders always come first.
pub fn compare(one: &Entry, other: &Entry, column: Column, is_reversed: bool) -> Ordering {
    let order = match column {
        Column::Name => Ordering::Equal,
        // The size of a folder says nothing about its files.
        Column::Size if one.is_folder => Ordering::Equal,
        Column::Size => one.size.cmp(&other.size),
        Column::Modified => one.modified.cmp(&other.modified),
    };
    let order = order.then_with(|| compare_names(&one.name, &other.name));
    let order = if is_reversed { order.reverse() } else { order };
    other.is_folder.cmp(&one.is_folder).then(order)
}

/// Compares the numbers in the names by their values, so `a2` comes before `a10`.
fn compare_names(one: &str, other: &str) -> Ordering {
    let (one_low, other_low) = (one.to_lowercase(), other.to_lowercase());
    let (mut a, mut b) = (&*one_low, &*other_low);
    loop {
        let (Some(first), Some(second)) = (a.chars().next(), b.chars().next()) else {
            return a.len().cmp(&b.len()).then_with(|| one.cmp(other));
        };
        if first.is_ascii_digit() && second.is_ascii_digit() {
            let (number, rest) = number(a);
            let (other_number, other_rest) = self::number(b);
            // A longer number without zeros at its start is larger.
            let order = number.len().cmp(&other_number.len());
            let order = order.then_with(|| number.cmp(other_number));
            if order.is_ne() {
                return order;
            }
            (a, b) = (rest, other_rest);
        } else if first == second {
            (a, b) = (&a[first.len_utf8()..], &b[second.len_utf8()..]);
        } else {
            return first.cmp(&second);
        }
    }
}

/// The number at the start of the text, without zeros at its start, and the text after it.
fn number(text: &str) -> (&str, &str) {
    let end = text.find(|letter: char| !letter.is_ascii_digit());
    let (number, rest) = text.split_at(end.unwrap_or(text.len()));
    (number.trim_start_matches('0'), rest)
}

/// The indexes of the names that match, with the best match first.
pub fn search<'a>(query: &str, names: impl Iterator<Item = (usize, &'a str)>) -> Vec<usize> {
    let query = Query::parse(query, CaseMatching::Ignore, Normalization::Smart);
    let mut matcher = Matcher::new(Config::DEFAULT);
    let mut buffer = Vec::new();
    let mut found: Vec<_> = names
        .filter_map(|(index, name)| {
            let score = query.score(Utf32Str::new(name, &mut buffer), &mut matcher)?;
            Some((score, index))
        })
        .collect();
    found.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
    found.into_iter().map(|(_, index)| index).collect()
}

/// A folder in the sidebar.
#[derive(Debug, Clone, PartialEq)]
pub struct Place {
    pub name: String,
    pub path: PathBuf,
    pub icon: Icon,
}

/// The groups of the sidebar: the folders of the user, the bookmarks, and the disks.
pub fn places(home: &Path) -> Vec<Vec<Place>> {
    let config = std::env::var_os("XDG_CONFIG_HOME");
    let config = config.map_or_else(|| home.join(".config"), PathBuf::from);
    let read = |path: PathBuf| fs::read_to_string(path).unwrap_or_default();
    let place = |name: &str, path: PathBuf, icon| Place {
        name: name.into(),
        path,
        icon,
    };
    let mut own = vec![place("Home", home.into(), Icon::Home)];
    let folders = user_folders(&read(config.join("user-dirs.dirs")), home);
    own.extend(
        folders
            .into_iter()
            .map(|path| place(&name(&path), path, Icon::Folder)),
    );
    let bookmarks = bookmarks(&read(config.join("gtk-3.0/bookmarks")));
    let bookmarks = bookmarks
        .into_iter()
        .map(|(name, path)| place(&name, path, Icon::Bookmark));
    let mut disks = vec![place("Computer", "/".into(), Icon::Laptop)];
    let mounts = mounts(&read("/proc/self/mounts".into()));
    disks.extend(
        mounts
            .into_iter()
            .map(|path| place(&name(&path), path, Icon::Disk)),
    );
    let groups = [own, bookmarks.collect(), disks];
    let groups = groups.map(|group: Vec<Place>| {
        let folders = group.into_iter().filter(|place| place.path.is_dir());
        folders.collect::<Vec<_>>()
    });
    groups
        .into_iter()
        .filter(|group| !group.is_empty())
        .collect()
}

/// The name of a folder for the user.
pub fn name(path: &Path) -> String {
    let name = path.file_name().unwrap_or(path.as_os_str());
    name.to_string_lossy().into_owned()
}

/// Reads `user-dirs.dirs`. Without a line for a folder, the folder has its usual name.
fn user_folders(file: &str, home: &Path) -> Vec<PathBuf> {
    let folders = [
        ("DESKTOP", "Desktop"),
        ("DOCUMENTS", "Documents"),
        ("DOWNLOAD", "Downloads"),
        ("MUSIC", "Music"),
        ("PICTURES", "Pictures"),
        ("VIDEOS", "Videos"),
    ];
    let folder = |(key, usual): (&str, &str)| {
        let start = format!("XDG_{key}_DIR=");
        let mut lines = file.lines().map(str::trim);
        let line = lines.find_map(|line| line.strip_prefix(&*start));
        let Some(value) = line.map(|value| value.trim_matches('"')) else {
            return home.join(usual);
        };
        match value.strip_prefix("$HOME") {
            Some(rest) => home.join(rest.trim_start_matches('/')),
            None => value.into(),
        }
    };
    let folders = folders.into_iter().map(folder);
    // A folder that is the home directory is turned off.
    folders.filter(|path| path != home).collect()
}

/// Reads the bookmarks of GTK. Each line has a URL, and possibly a name.
fn bookmarks(file: &str) -> Vec<(String, PathBuf)> {
    let lines = file.lines().filter_map(|line| {
        let (url, label) = line.split_once(' ').unwrap_or((line, ""));
        let path = local_file(url)?;
        let label = match label {
            "" => name(&path),
            label => label.to_owned(),
        };
        Some((label, path))
    });
    lines.collect()
}

/// The disks of the user in `/proc/self/mounts`.
fn mounts(file: &str) -> Vec<PathBuf> {
    let paths = file.lines().filter_map(|line| {
        let path = line.split(' ').nth(1)?;
        let is_disk = ["/run/media/", "/media/", "/mnt/"]
            .iter()
            .any(|start| path.starts_with(start));
        is_disk.then(|| PathBuf::from(unescape(path)))
    });
    paths.collect()
}

/// A space is `\040` in this file.
fn unescape(text: &str) -> OsString {
    let mut bytes = Vec::new();
    let mut rest = text.as_bytes();
    while let [first, tail @ ..] = rest {
        let digits = (*first == b'\\').then(|| tail.get(..3)).flatten();
        let digits = digits.and_then(|digits| std::str::from_utf8(digits).ok());
        match digits.and_then(|digits| u8::from_str_radix(digits, 8).ok()) {
            Some(byte) => {
                bytes.push(byte);
                rest = &tail[3..];
            }
            None => {
                bytes.push(*first);
                rest = tail;
            }
        }
    }
    OsString::from_vec(bytes)
}

/// For example "1.2 MB". The units are the same as in GTK.
pub fn size(bytes: u64) -> String {
    let mut amount = bytes as f64;
    if bytes < 1000 {
        return format!("{bytes} B");
    }
    for unit in ["kB", "MB", "GB"] {
        amount /= 1000.0;
        if amount < 999.95 {
            return format!("{amount:.1} {unit}");
        }
    }
    format!("{:.1} TB", amount / 1000.0)
}

/// The time today, or the day before that.
pub fn date(time: SystemTime, now: DateTime<Local>) -> String {
    let time = DateTime::<Local>::from(time);
    let days = now.date_naive() - time.date_naive();
    let format = match days.num_days() {
        0 => "%H:%M",
        1 => "Yesterday",
        _ if time.year() == now.year() => "%-d %b",
        _ => "%-d %b %Y",
    };
    time.format(format).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn types() -> Types {
        let mut types = Types::default();
        types.add(
            "# comment\n50:application/gzip:*.gz\n50:application/x-compressed-tar:*.tar.gz\n\
             50:image/png:*.png\n50:text/x-python:*.py\n10:text/x-other:*.py\n\
             50:text/x-makefile:makefile\n50:text/x-readme:readme*\n50:image/svg+xml:*.svg\n",
            "image/svg+xml application/xml\napplication/xml text/plain\n",
            "image/x-png image/png\n",
        );
        types
    }

    #[test]
    fn the_name_shows_the_type() {
        let types = types();
        let of = |name| types.of(name).unwrap_or_default();
        assert_eq!(of("a.TAR.gz"), "application/x-compressed-tar");
        assert_eq!(of("a.b.gz"), "application/gzip");
        assert_eq!(of("a.py"), "text/x-python");
        assert_eq!(of("Makefile"), "text/x-makefile");
        assert_eq!(of("README.new"), "text/x-readme");
        assert_eq!(of("png"), "");
    }

    #[test]
    fn a_type_has_more_general_types() {
        let types = types();
        assert!(types.is_a("image/png", "image/*"));
        assert!(types.is_a("image/png", "image/x-png"));
        assert!(types.is_a("image/svg+xml", "text/plain"));
        assert!(types.is_a("text/x-python", "text/plain"));
        assert!(types.is_a("image/png", "application/octet-stream"));
        assert!(!types.is_a("image/png", "text/plain"));
        assert!(!types.is_a("text/plain", "text/x-python"));
    }

    fn entry(name: &str, is_folder: bool, size: u64) -> Entry {
        Entry {
            path: name.into(),
            name: name.into(),
            is_folder,
            is_hidden: false,
            size,
            modified: None,
            kind: "image/png".into(),
            icon: None,
        }
    }

    #[test]
    fn a_filter_ignores_the_case_of_the_name() {
        let filter = |rule| Filter {
            name: String::new(),
            rules: vec![rule],
        };
        let check = Check::new(&filter(Rule::Name("*.[jJ]pg".into())));
        assert!(check.allows(&entry("a.JPG", false, 0)));
        assert!(!check.allows(&entry("a.png", false, 0)));
        let check = Check::new(&filter(Rule::Name("*.*".into())));
        assert!(check.allows(&entry("README", false, 0)));
        let check = Check::new(&filter(Rule::Kind("image/*".into())));
        assert!(check.allows(&entry("a", false, 0)));
    }

    #[test]
    fn the_order_uses_the_values_of_numbers() {
        let mut entries = [
            entry("a10", false, 1),
            entry("a2", false, 3),
            entry("B", false, 2),
            entry("a002b", false, 4),
            entry("z", true, 9),
        ];
        let mut names = |column, is_reversed| {
            entries.sort_by(|one, other| compare(one, other, column, is_reversed));
            entries.clone().map(|entry| entry.name).join(" ")
        };
        assert_eq!(names(Column::Name, false), "z a2 a002b a10 B");
        assert_eq!(names(Column::Name, true), "z B a10 a002b a2");
        assert_eq!(names(Column::Size, true), "z a002b a2 B a10");
    }

    #[test]
    fn reads_the_places() {
        let home = Path::new("/home/me");
        let file = "XDG_DOWNLOAD_DIR=\"$HOME/dl\"\nXDG_MUSIC_DIR=\"$HOME/\"\n\
                    XDG_VIDEOS_DIR=\"/data/video\"\n";
        let folders = user_folders(file, home);
        assert!(folders.contains(&"/home/me/dl".into()));
        assert!(folders.contains(&"/home/me/Documents".into()));
        assert!(folders.contains(&"/data/video".into()));
        assert_eq!(folders.len(), 5);
        assert_eq!(
            bookmarks("file:///a%20b\nfile:///c My files\nsftp://x/y\n"),
            [
                ("a b".into(), "/a b".into()),
                ("My files".into(), "/c".into())
            ]
        );
        let file = "tmpfs /tmp tmpfs rw 0 0\n/dev/sda1 /run/media/me/USB\\040disk vfat rw 0 0\n";
        assert_eq!(mounts(file), [Path::new("/run/media/me/USB disk")]);
    }

    #[test]
    fn reads_a_folder() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("text"), "é").unwrap();
        fs::write(dir.path().join("data"), [0, 1]).unwrap();
        fs::create_dir(dir.path().join(".folder")).unwrap();
        std::os::unix::fs::symlink("nothing", dir.path().join("link")).unwrap();
        let mut entries = list(dir.path()).unwrap();
        entries.sort_by(|one, other| compare(one, other, Column::Name, false));
        let kinds: Vec<_> = entries.iter().map(|one| (&*one.name, &*one.kind)).collect();
        assert_eq!(
            kinds,
            [
                (".folder", FOLDER),
                ("data", UNKNOWN),
                ("link", UNKNOWN),
                ("text", TEXT)
            ]
        );
        assert!(entries[0].is_hidden && entries[0].is_folder);
        assert!(list(&dir.path().join("nothing")).is_err());
    }

    #[test]
    fn sizes_and_dates_are_short() {
        let sizes = [999, 1000, 1_234_567, 999_999_999].map(size);
        assert_eq!(sizes, ["999 B", "1.0 kB", "1.2 MB", "1.0 GB"]);
        let time = |year, month, day| {
            let time = Local.with_ymd_and_hms(year, month, day, 12, 5, 0);
            time.unwrap()
        };
        let now = time(2026, 3, 1);
        let date = |year, month, day| super::date(time(year, month, day).into(), now);
        assert_eq!(date(2026, 3, 1), "12:05");
        assert_eq!(date(2026, 2, 28), "Yesterday");
        assert_eq!(date(2026, 1, 2), "2 Jan");
        assert_eq!(date(2025, 12, 31), "31 Dec 2025");
    }
}
