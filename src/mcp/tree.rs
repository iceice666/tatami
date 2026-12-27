//! Reads the names and the positions of buttons, fields, and texts from the apps.
//!
//! The apps give this data to screen readers through AT-SPI, a D-Bus protocol. The agent has its own
//! bus, so only its own apps are there.

use std::collections::HashMap;
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use futures_util::stream::{self, StreamExt};
use zbus::Connection;
use zbus::connection::Builder;
use zbus::zvariant::{DynamicType, OwnedObjectPath, OwnedValue};

use crate::compositor::remote::AgentWindow;

/// An app can have a very large number of elements.
const MAX_ELEMENTS: usize = 4000;
const MAX_LINES: usize = 300;
/// The number of elements that are read at the same time.
const PARALLEL: usize = 32;
const TIMEOUT: Duration = Duration::from_secs(10);
const MAX_NAME: usize = 160;

const ACCESSIBLE: &str = "org.a11y.atspi.Accessible";
const REGISTRY: &str = "org.a11y.atspi.Registry";
const ROOT: &str = "/org/a11y/atspi/accessible/root";
/// The positions are relative to the window. Wayland apps do not know where their windows are.
const IN_WINDOW: u32 = 1;

/// The numbers of the states, from the list in AT-SPI.
mod state {
    pub const CHECKED: u32 = 4;
    pub const EDITABLE: u32 = 7;
    pub const EXPANDED: u32 = 10;
    pub const FOCUSED: u32 = 12;
    pub const PRESSED: u32 = 20;
    pub const SELECTED: u32 = 23;
    pub const SENSITIVE: u32 = 24;
    pub const SHOWING: u32 = 25;
}

/// The name of an app on the bus, and the path of an element.
type Address = (String, OwnedObjectPath);

/// An element that is not read yet.
struct Next {
    address: Address,
    /// The index of the parent, or `None` for a window.
    parent: Option<usize>,
    /// This is added to the positions from the app.
    offset: Option<(i32, i32)>,
}

#[derive(Debug, Clone, Default)]
struct Element {
    depth: usize,
    role: String,
    name: String,
    /// The text in a field.
    value: String,
    states: u64,
    /// The corner and the size on the screen.
    area: Option<(i32, i32, i32, i32)>,
    children: Vec<usize>,
}

impl Element {
    fn is(&self, state: u32) -> bool {
        self.states & (1 << state) != 0
    }

    /// The elements without a name mostly put other elements in order.
    fn is_useful(&self) -> bool {
        const CONTROLS: [&str; 12] = [
            "button",
            "push button",
            "toggle button",
            "check box",
            "radio button",
            "entry",
            "text",
            "combo box",
            "link",
            "menu item",
            "slider",
            "spin button",
        ];
        let is_named = !self.name.trim().is_empty() || !self.value.trim().is_empty();
        // This repeats the text of the element around it.
        self.role != "inline text box" && (is_named || CONTROLS.contains(&&*self.role))
    }

    fn line(&self, depth: usize) -> String {
        let mut line = format!("{}- {}", "  ".repeat(depth), self.role);
        let short = |text: &str| {
            let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
            match text.char_indices().nth(MAX_NAME) {
                Some((end, _)) => format!("{}…", &text[..end]),
                None => text,
            }
        };
        if !self.name.trim().is_empty() {
            line += &format!(" \"{}\"", short(&self.name));
        }
        if !self.value.trim().is_empty() && self.value != self.name {
            line += &format!(" with the text \"{}\"", short(&self.value));
        }
        if let Some((x, y, width, height)) = self.area {
            line += &format!(" at [{}, {}]", x + width / 2, y + height / 2);
        }
        let states = [
            (state::FOCUSED, "focused"),
            (state::CHECKED, "checked"),
            (state::PRESSED, "pressed"),
            (state::SELECTED, "selected"),
            (state::EXPANDED, "expanded"),
        ];
        for (state, name) in states {
            if self.is(state) {
                line += &format!(", {name}");
            }
        }
        if !self.is(state::SENSITIVE) && self.role.contains("button") {
            line += ", disabled";
        }
        line
    }
}

/// Reads all visible elements. With a text, only the elements that contain it.
pub async fn read(bus: &str, windows: &[AgentWindow], search: Option<&str>) -> Result<String> {
    let work = async {
        let bus = Builder::address(bus)?.build().await?;
        let answer = bus
            .call_method(
                Some("org.a11y.Bus"),
                "/org/a11y/bus",
                Some("org.a11y.Bus"),
                "GetAddress",
                &(),
            )
            .await
            .context("The service for accessibility is not installed")?;
        let address: String = answer.body().deserialize()?;
        let bus = Builder::address(&*address)?.build().await?;
        elements(&bus, windows).await
    };
    let elements = tokio::time::timeout(TIMEOUT, work).await;
    let elements = elements.context("The apps did not answer in time")??;
    ensure!(
        elements.iter().any(Element::is_useful),
        "The apps have no data about their elements. Use screenshot"
    );
    Ok(describe(&elements, search))
}

async fn elements(bus: &Connection, windows: &[AgentWindow]) -> Result<Vec<Element>> {
    let root = (REGISTRY.to_owned(), OwnedObjectPath::try_from(ROOT)?);
    let apps = children(bus, &root).await?;
    let mut elements: Vec<Element> = Vec::new();
    let mut next = Vec::new();
    for app in apps {
        for window in children(bus, &app).await.unwrap_or_default() {
            next.push(Next {
                address: window,
                parent: None,
                offset: None,
            });
        }
    }
    while !next.is_empty() && elements.len() < MAX_ELEMENTS {
        next.truncate(MAX_ELEMENTS - elements.len());
        let reads = next.iter().map(|next| element(bus, &next.address));
        let found: Vec<_> = stream::iter(reads).buffered(PARALLEL).collect().await;
        let mut below = Vec::new();
        for (Next { parent, offset, .. }, found) in std::mem::take(&mut next).into_iter().zip(found)
        {
            // The element can be gone.
            let Some((mut element, children)) = found else {
                continue;
            };
            let offset = match parent {
                Some(_) => offset,
                None => match corner_of(&element.name, windows) {
                    Some(corner) => Some(corner),
                    // This window is behind another one.
                    None => continue,
                },
            };
            if parent.is_some() && !element.is(state::SHOWING) {
                continue;
            }
            if let (Some(area), Some((x, y))) = (&mut element.area, offset) {
                area.0 += x;
                area.1 += y;
            }
            element.depth = parent.map_or(0, |parent| elements[parent].depth + 1);
            let index = elements.len();
            if let Some(parent) = parent {
                elements[parent].children.push(index);
            }
            elements.push(element);
            below.extend(children.into_iter().map(|address| Next {
                address,
                parent: Some(index),
                offset,
            }));
        }
        next = below;
    }
    Ok(elements)
}

/// The corner of the visible window with this title. The apps count from the edge of the shadow.
fn corner_of(title: &str, windows: &[AgentWindow]) -> Option<(i32, i32)> {
    let visible = || windows.iter().filter(|window| window.area.is_some());
    let same = visible().find(|window| window.title.as_deref() == Some(title));
    // Some apps have a different name for the same window.
    let is_unknown = windows
        .iter()
        .all(|window| window.title.as_deref() != Some(title));
    let only = visible()
        .next()
        .filter(|_| is_unknown && visible().count() == 1);
    let window = same.or(only)?;
    let area = window.area?;
    Some((
        area.x as i32 - window.shadow.0,
        area.y as i32 - window.shadow.1,
    ))
}

async fn call<B>(
    bus: &Connection,
    (name, path): &Address,
    interface: &str,
    method: &str,
    body: &B,
) -> Result<zbus::Message>
where
    B: serde::Serialize + DynamicType,
{
    let message = bus.call_method(Some(&**name), path, Some(interface), method, body);
    Ok(message.await?)
}

async fn children(bus: &Connection, address: &Address) -> Result<Vec<Address>> {
    let answer = call(bus, address, ACCESSIBLE, "GetChildren", &()).await?;
    Ok(answer.body().deserialize()?)
}

async fn element(bus: &Connection, address: &Address) -> Option<(Element, Vec<Address>)> {
    let properties = async {
        let interface = "org.freedesktop.DBus.Properties";
        let answer = call(bus, address, interface, "GetAll", &ACCESSIBLE).await?;
        let mut all: HashMap<String, OwnedValue> = answer.body().deserialize()?;
        let name = all
            .remove("Name")
            .and_then(|name| String::try_from(name).ok());
        anyhow::Ok(name.unwrap_or_default())
    };
    let role = async {
        let answer = call(bus, address, ACCESSIBLE, "GetRoleName", &()).await?;
        anyhow::Ok(answer.body().deserialize::<String>()?)
    };
    let states = async {
        let answer = call(bus, address, ACCESSIBLE, "GetState", &()).await?;
        let states: Vec<u32> = answer.body().deserialize()?;
        let part = |index: usize| u64::from(states.get(index).copied().unwrap_or_default());
        anyhow::Ok(part(0) | part(1) << 32)
    };
    let area = async {
        let interface = "org.a11y.atspi.Component";
        let answer = call(bus, address, interface, "GetExtents", &IN_WINDOW).await?;
        let area: ((i32, i32, i32, i32),) = answer.body().deserialize()?;
        anyhow::Ok(area.0)
    };
    let (name, role, states, area, children) =
        tokio::join!(properties, role, states, area, children(bus, address));
    let mut element = Element {
        role: role.ok()?,
        name: name.unwrap_or_default(),
        states: states.ok()?,
        area: area
            .ok()
            .filter(|(.., width, height)| *width > 0 && *height > 0),
        ..Element::default()
    };
    if element.is(state::EDITABLE) {
        let text = call(
            bus,
            address,
            "org.a11y.atspi.Text",
            "GetText",
            &(0_i32, -1_i32),
        );
        let text = text.await.ok();
        let text = text.and_then(|answer| answer.body().deserialize::<String>().ok());
        element.value = text.unwrap_or_default();
    }
    Some((element, children.unwrap_or_default()))
}

fn describe(elements: &[Element], search: Option<&str>) -> String {
    let mut lines = Vec::new();
    if let Some(search) = search {
        let search = search.to_lowercase();
        let has = |text: &str| text.to_lowercase().contains(&search);
        let found = elements
            .iter()
            .filter(|element| element.is_useful() && (has(&element.name) || has(&element.value)));
        lines.extend(found.map(|element| element.line(0)));
        if lines.is_empty() {
            return "No visible element has this text.".into();
        }
    } else {
        let mut stack: Vec<(usize, usize)> = Vec::new();
        let roots = elements.iter().enumerate().rev();
        stack.extend(
            roots
                .filter(|(_, one)| one.depth == 0)
                .map(|(index, _)| (index, 0)),
        );
        while let Some((index, depth)) = stack.pop() {
            let element = &elements[index];
            let is_useful = element.is_useful();
            if is_useful {
                lines.push(element.line(depth));
            }
            let depth = depth + usize::from(is_useful);
            stack.extend(element.children.iter().rev().map(|child| (*child, depth)));
        }
    }
    if lines.len() > MAX_LINES {
        let more = lines.len() - MAX_LINES;
        lines.truncate(MAX_LINES);
        lines.push(format!(
            "There are {more} more elements. Use \"text\" to search."
        ));
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compositor::remote::Area;

    fn element(role: &str, name: &str, depth: usize, children: &[usize]) -> Element {
        Element {
            depth,
            role: role.into(),
            name: name.into(),
            states: 1 << state::SENSITIVE,
            area: Some((10, 20, 100, 40)),
            children: children.into(),
            ..Element::default()
        }
    }

    #[test]
    fn the_list_has_only_useful_elements() {
        let mut elements = [
            element("frame", "Page", 0, &[1, 2]),
            element("panel", "", 1, &[3]),
            element("push button", "Save  the\nfile", 1, &[]),
            element("entry", "", 2, &[]),
        ];
        elements[3].value = "abc".into();
        elements[3].states |= 1 << state::FOCUSED;
        elements[2].states = 0;
        let expected = "- frame \"Page\" at [60, 40]\n  \
                        - entry with the text \"abc\" at [60, 40], focused\n  \
                        - push button \"Save the file\" at [60, 40], disabled";
        assert_eq!(describe(&elements, None), expected);
        let found = "- push button \"Save the file\" at [60, 40], disabled";
        assert_eq!(describe(&elements, Some("SAVE")), found);
        assert!(describe(&elements, Some("nothing")).starts_with("No visible"));
    }

    #[test]
    fn the_positions_start_at_the_corner_of_the_window() {
        let area = Area {
            x: 10.0,
            y: 12.0,
            width: 100.0,
            height: 100.0,
        };
        let window = |title: &str, area| AgentWindow {
            id: 1,
            title: Some(title.into()),
            app_id: None,
            area,
            shadow: (3, 4),
            focused: false,
        };
        let windows = [window("a", Some(area)), window("b", None)];
        assert_eq!(corner_of("a", &windows), Some((7, 8)));
        assert_eq!(corner_of("b", &windows), None);
        assert_eq!(corner_of("different", &windows), Some((7, 8)));
    }
}
