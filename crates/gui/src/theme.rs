//! One palette for both the style sheet and the hand-drawn widgets, in a dark
//! and a light version that follow the system preference.

use adw::prelude::*;
use gtk::gdk;
use gtk4 as gtk;
use libadwaita as adw;

/// 0xRRGGBBAA
#[derive(Clone, Copy)]
pub struct Color(u32);

impl Color {
    pub fn rgba(self) -> gdk::RGBA {
        let c = |shift: u32| ((self.0 >> shift) & 0xff) as f32 / 255.0;
        gdk::RGBA::new(c(24), c(16), c(8), c(0))
    }

    pub fn alpha(self, a: f32) -> gdk::RGBA {
        self.rgba().with_alpha(a)
    }
}

pub struct Palette {
    pub window: Color,
    /// Cards.
    pub surface: Color,
    /// Buttons and other controls on a card.
    pub raised: Color,
    /// Sunken displays: the graph, meter tracks.
    pub well: Color,
    pub line: Color,
    pub line_strong: Color,
    pub text: Color,
    pub muted: Color,
    /// Orange that is readable as text.
    pub accent: Color,
    /// Orange behind text, and the text on it.
    pub fill: Color,
    pub on_fill: Color,
    /// Orange for drawn lines.
    pub curve: Color,
    pub good: Color,
    /// A level being pushed: hot meters, gain reduction. Readable as text.
    pub warn: Color,
    pub danger: Color,
    pub danger_fill: Color,
    /// Slider handles.
    pub thumb: Color,
    pub thumb_edge: Color,
    pub thumb_off: Color,
}

const DARK: Palette = Palette {
    window: Color(0x17181aff),
    surface: Color(0x202124ff),
    raised: Color(0x2d2f33ff),
    well: Color(0x121315ff),
    line: Color(0xffffff14),
    line_strong: Color(0xffffff29),
    text: Color(0xecedeeff),
    muted: Color(0xa2a5abff),
    accent: Color(0xf98a3cff),
    fill: Color(0xf97316ff),
    on_fill: Color(0x1c0f05ff),
    curve: Color(0xf97316ff),
    good: Color(0x41b873ff),
    warn: Color(0xf5b544ff),
    danger: Color(0xff7369ff),
    danger_fill: Color(0xd92d20ff),
    thumb: Color(0xe4e5e7ff),
    thumb_edge: Color(0x0c0d0eff),
    thumb_off: Color(0x5c5f65ff),
};

const LIGHT: Palette = Palette {
    window: Color(0xeeeff1ff),
    surface: Color(0xffffffff),
    raised: Color(0xe9eaedff),
    well: Color(0xf1f2f4ff),
    line: Color(0x1416191c),
    line_strong: Color(0x14161933),
    text: Color(0x1b1c1fff),
    muted: Color(0x5b5f66ff),
    accent: Color(0xbf400aff),
    fill: Color(0xcf4a0aff),
    on_fill: Color(0xffffffff),
    curve: Color(0xe2520aff),
    good: Color(0x16a34aff),
    // Ochre, so that it never reads as the orange accent.
    warn: Color(0x8f5f00ff),
    danger: Color(0xc4261bff),
    danger_fill: Color(0xd92d20ff),
    thumb: Color(0xffffffff),
    thumb_edge: Color(0x9a9da3ff),
    thumb_off: Color(0xdfe1e4ff),
};

pub fn palette() -> &'static Palette {
    if is_dark() { &DARK } else { &LIGHT }
}

pub fn is_dark() -> bool {
    adw::StyleManager::default().is_dark()
}

fn tokens(dark: bool) -> String {
    let p = if dark { &DARK } else { &LIGHT };
    let vars = [
        ("window-bg-color", p.window),
        ("window-fg-color", p.text),
        ("view-bg-color", p.surface),
        ("view-fg-color", p.text),
        ("headerbar-bg-color", p.window),
        ("headerbar-fg-color", p.text),
        ("headerbar-backdrop-color", p.window),
        ("card-bg-color", p.surface),
        ("card-fg-color", p.text),
        ("dialog-bg-color", p.surface),
        ("dialog-fg-color", p.text),
        ("popover-bg-color", p.surface),
        ("popover-fg-color", p.text),
        ("accent-bg-color", p.fill),
        ("accent-fg-color", p.on_fill),
        ("accent-color", p.accent),
        ("destructive-color", p.danger),
        ("destructive-bg-color", p.danger_fill),
        ("fs-raised", p.raised),
        ("fs-well", p.well),
        ("fs-line", p.line),
        ("fs-line-strong", p.line_strong),
        ("fs-muted", p.muted),
        ("fs-good", p.good),
        ("fs-warn", p.warn),
        ("fs-danger", p.danger),
        ("fs-surface", p.surface),
        // The raised segment of a segmented toggle.
        ("fs-chip-bg", if dark { p.raised } else { p.surface }),
    ];
    let mut body: String = vars
        .iter()
        .map(|(n, c)| format!("--{n}:#{:08x};", c.0))
        .collect();
    // Light cards sit on a light window: a faint shadow lifts them.
    body.push_str(if dark {
        "--fs-panel-shadow:none;"
    } else {
        "--fs-panel-shadow:0 1px 2px alpha(black,0.05),0 1px 0 alpha(black,0.03);"
    });
    format!(":root{{{body}}}")
}

/// Load the style sheet and keep it in step with the system preference.
pub fn install() {
    let Some(display) = gdk::Display::default() else {
        return;
    };
    let add = |p: &gtk::CssProvider| {
        gtk::style_context_add_provider_for_display(
            &display,
            p,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
    };
    let colors = gtk::CssProvider::new();
    colors.load_from_string(&tokens(is_dark()));
    add(&colors);
    let rules = gtk::CssProvider::new();
    rules.connect_parsing_error(|_, section, e| log::warn!("style.css {section:?}: {e}"));
    rules.load_from_string(include_str!("style.css"));
    add(&rules);
    adw::StyleManager::default().connect_dark_notify(move |_| {
        colors.load_from_string(&tokens(is_dark()));
        for w in gtk::Window::list_toplevels() {
            redraw(&w);
        }
    });
}

/// Hand-drawn widgets do not notice a palette change by themselves.
fn redraw(w: &gtk::Widget) {
    w.queue_draw();
    let mut child = w.first_child();
    while let Some(c) = child {
        redraw(&c);
        child = c.next_sibling();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn luminance(c: Color) -> f32 {
        let f = |shift: u32| {
            let v = ((c.0 >> shift) & 0xff) as f32 / 255.0;
            if v <= 0.04045 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * f(24) + 0.7152 * f(16) + 0.0722 * f(8)
    }

    fn contrast(a: Color, b: Color) -> f32 {
        let (a, b) = (luminance(a), luminance(b));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    #[test]
    fn text_is_readable_in_both_themes() {
        for p in [&DARK, &LIGHT] {
            for bg in [p.window, p.surface, p.well] {
                for fg in [p.text, p.muted, p.accent, p.warn, p.danger] {
                    assert!(
                        contrast(fg, bg) >= 4.5,
                        "{:08x} on {:08x}: {}",
                        fg.0,
                        bg.0,
                        contrast(fg, bg)
                    );
                }
                for line in [p.curve, p.good] {
                    assert!(
                        contrast(line, bg) >= 2.8,
                        "{:08x} on {:08x}: {}",
                        line.0,
                        bg.0,
                        contrast(line, bg)
                    );
                }
            }
            assert!(contrast(p.on_fill, p.fill) >= 4.5);
            assert!(contrast(Color(0xffffffff), p.danger_fill) >= 4.5);
        }
    }

    #[test]
    fn every_theme_defines_the_same_tokens() {
        let names = |css: &str| {
            css.trim_start_matches(":root{")
                .trim_end_matches('}')
                .split(';')
                .filter_map(|d| d.split_once(':').map(|(n, _)| n.to_owned()))
                .collect::<Vec<_>>()
        };
        let (dark, light) = (tokens(true), tokens(false));
        assert!(dark.contains("--fs-warn:#f5b544ff;"));
        assert!(light.contains("--fs-chip-bg:#ffffffff;"));
        assert!(dark.contains("--fs-panel-shadow:none;"));
        assert_eq!(names(&dark), names(&light));
    }
}
