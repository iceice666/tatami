//! The icons of the shell. Each one has 24 × 24 units and one color.

use std::path::Path;

use iced::widget::{Svg, image, svg};
use iced::{Color, Element};

macro_rules! icons {
    ($($name:ident $shapes:literal)*) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub enum Icon {
            $($name,)*
        }

        impl Icon {
            const fn source(self) -> &'static str {
                match self {
                    $(Self::$name => concat!(
                        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" "##,
                        r##"fill="none" stroke="#000" stroke-width="2" "##,
                        r##"stroke-linecap="round" stroke-linejoin="round">"##,
                        $shapes,
                        "</svg>",
                    ),)*
                }
            }

            #[cfg(test)]
            const ALL: &[Self] = &[$(Self::$name,)*];
        }
    };
}

icons! {
    Back r#"<path d="M15 5l-7 7 7 7"/>"#
    Open r#"<path d="M9 5l7 7-7 7"/>"#
    More r#"<path d="M5 12h.01M12 12h.01M19 12h.01" stroke-width="3"/>"#
    Wifi r#"<path d="M3 9.5a13 13 0 0 1 18 0M6.5 13a8 8 0 0 1 11 0M10 16.5a3 3 0 0 1 4 0M12 20h.01"/>"#
    Bluetooth r#"<path d="M7 7.5l10 9-5 4.5V3l5 4.5-10 9"/>"#
    Bell r#"<path d="M6 16V11a6 6 0 0 1 12 0v5l1.5 2h-15zM10 21h4"/>"#
    BellOff r#"<path d="M6 16V11a6 6 0 0 1 12 0v5l1.5 2h-15zM10 21h4M4 3l16 18"/>"#
    Close r#"<path d="M6 6l12 12M18 6L6 18"/>"#
    Clear r#"<path d="M4 7h16M9 7V4h6v3M6 7l1 13h10l1-13"/>"#
    Agent r#"<path d="M5 9h14v10H5zM12 9V5M2.5 13v3M21.5 13v3M9.5 16h5"/><circle cx="12" cy="4" r="1"/><circle cx="9" cy="13" r=".8"/><circle cx="15" cy="13" r=".8"/>"#
    Check r#"<path d="M5 12.5l4.5 4.5L19 7.5"/>"#
    Window r#"<path d="M3 5h18v14H3zM3 9h18"/>"#
    RadioOn r#"<circle cx="12" cy="12" r="8"/><circle cx="12" cy="12" r="3" fill="black"/>"#
    RadioOff r#"<circle cx="12" cy="12" r="8"/>"#
    BoxOn r#"<path d="M4 4h16v16H4zM8 12l3 3 5-6"/>"#
    BoxOff r#"<path d="M4 4h16v16H4z"/>"#
    Lock r#"<path d="M5 11h14v9H5zM8 11V8a4 4 0 0 1 8 0v3"/>"#
    LogOut r#"<path d="M10 4H5v16h5M14 8l4 4-4 4M18 12H9"/>"#
    Restart r#"<path d="M19 12a7 7 0 1 1-2-5M17 3v4h-4"/>"#
    Shutdown r#"<path d="M12 3v8M7 6a8 8 0 1 0 10 0"/>"#
    Moon r#"<path d="M20 14.5A8.5 8.5 0 0 1 9.5 4 8.5 8.5 0 1 0 20 14.5z"/>"#
    Network r#"<circle cx="12" cy="5" r="2.5"/><circle cx="5" cy="18" r="2.5"/><circle cx="19" cy="18" r="2.5"/><path d="M11 7.5L6.5 15.5M13 7.5l4.5 8M7.5 18h9"/>"#
    Laptop r#"<path d="M5 5h14v10H5zM2 19h20"/>"#
    Display r#"<path d="M3 4h18v12H3zM8 20h8M12 16v4"/>"#
    Mirror r#"<path d="M3 4h12v9H3zM9 17v3h12v-9h-2"/>"#
    Extend r#"<path d="M2 6h9v11H2zM13 6h9v11h-9z"/>"#
    Speaker r#"<path d="M4 9.5v5h3.5L12 19V5L7.5 9.5zM15.5 9a4 4 0 0 1 0 6M18 6a8 8 0 0 1 0 12"/>"#
    SpeakerOff r#"<path d="M4 9.5v5h3.5L12 19V5L7.5 9.5zM16 9.5l5 5M21 9.5l-5 5"/>"#
    Microphone r#"<path d="M9 6a3 3 0 0 1 6 0v5a3 3 0 0 1-6 0zM5.5 11a6.5 6.5 0 0 0 13 0M12 17.5V21"/>"#
    MicrophoneOff r#"<path d="M9 6a3 3 0 0 1 6 0v5a3 3 0 0 1-6 0zM5.5 11a6.5 6.5 0 0 0 13 0M12 17.5V21M4 3l16 18"/>"#
    Sun r#"<circle cx="12" cy="12" r="4"/><path d="M12 2.5v2M12 19.5v2M2.5 12h2M19.5 12h2M5.3 5.3l1.4 1.4M17.3 17.3l1.4 1.4M5.3 18.7l1.4-1.4M17.3 6.7l1.4-1.4"/>"#
    Battery r#"<path d="M3 8h15v8H3zM21 11v2M6 11v2"/>"#
    Plug r##"<path fill="#000" stroke="none" d="M7 2h3v5h4V2h3v5h2v4a7 7 0 0 1-6 6.92V22h-2v-4.08A7 7 0 0 1 5 11V7h2z"/>"##
    Leaf r##"<path fill="#000" stroke="none" d="M20 4c-6.6.15-11.4 2.4-14.05 6.25C3.6 13.65 3.4 18 3.4 18H2v2h9v-2H5.45c.08-.92.5-3.95 2.2-6.4C9.6 8.8 13 7 18 6.35c-.35 2.95-1.18 5.05-2.52 6.4-1.25 1.25-2.85 1.85-4.98 1.85h-.7l-1.2 2H10.5c2.65 0 4.78-.82 6.4-2.45C18.98 12.08 20 8.75 20 4z"/>"##
    Tray r##"<path fill="#000" stroke="none" d="M4 5h16v4H4zM4 11h7v8H4zM13 11h7v8h-7z"/>"##
    Controls r##"<g fill="#000" stroke="none"><rect x="3" y="3" width="10" height="7" rx="3.5"/><rect x="15" y="3" width="6" height="7" rx="2.5"/><rect x="3" y="13" width="7" height="8" rx="2.5"/><rect x="13" y="13" width="8" height="3" rx="1.5"/><rect x="13" y="19" width="8" height="3" rx="1.5"/></g>"##
    Previous r#"<path d="M18 6v12l-9-6zM6 6v12"/>"#
    Next r#"<path d="M6 6v12l9-6zM18 6v12"/>"#
    Play r#"<path d="M7 5v14l11-7z"/>"#
    Pause r#"<path d="M8 5v14M16 5v14"/>"#
    Up r#"<path d="M5 15l7-7 7 7"/>"#
    Down r#"<path d="M5 9l7 7 7-7"/>"#
    Home r#"<path d="M3 11.5L12 4l9 7.5M6 9.5V20h12V9.5"/>"#
    Folder r#"<path d="M3 6h6l2 2.5h10V19H3z"/>"#
    NewFolder r#"<path d="M3 6h6l2 2.5h10V19H3zM12 11v5M9.5 13.5h5"/>"#
    File r#"<path d="M6 3h8l5 5v13H6zM14 3v5h5"/>"#
    Bookmark r#"<path d="M7 4h10v16l-5-4-5 4z"/>"#
    Disk r#"<path d="M4 6h16v12H4zM4 13h16M16.5 15.5h.01"/>"#
    Hidden r#"<path d="M2.5 12S6 6 12 6s9.5 6 9.5 6-3.5 6-9.5 6-9.5-6-9.5-6zM4 3l16 18"/>"#
    Visible r#"<path d="M2.5 12S6 6 12 6s9.5 6 9.5 6-3.5 6-9.5 6-9.5-6-9.5-6z"/><circle cx="12" cy="12" r="2.5"/>"#
}

impl Icon {
    pub fn view<'a>(self, size: f32, color: Color) -> Svg<'a> {
        svg(svg::Handle::from_memory(self.source().as_bytes()))
            .width(size)
            .height(size)
            // The renderer does not use the alpha value of the color.
            .opacity(color.a)
            .style(move |_, _| svg::Style { color: Some(color) })
    }
}

/// An image from a file. A symbolic icon gets the color.
pub fn picture<'a, Message: 'a>(path: &Path, size: f32, color: Color) -> Element<'a, Message> {
    if path.extension().is_some_and(|kind| kind == "svg") {
        let name = path.file_stem().unwrap_or_default().to_string_lossy();
        let is_symbolic = name.ends_with("-symbolic");
        return svg(svg::Handle::from_path(path))
            .width(size)
            .height(size)
            .opacity(color.a)
            .style(move |_, _| svg::Style {
                color: is_symbolic.then_some(color),
            })
            .into();
    }
    image(image::Handle::from_path(path))
        .width(size)
        .height(size)
        .opacity(color.a)
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_icon_has_a_closed_tag() {
        for icon in Icon::ALL {
            let source = icon.source();
            assert_eq!(source.matches('<').count(), source.matches('>').count());
            assert!(source.ends_with("></svg>"), "{icon:?}");
        }
    }
}
