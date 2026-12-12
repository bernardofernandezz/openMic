//! A status chip: a coloured dot and a short word for a live state
//! ("Aberto", "Sem sinal", "Mudo").

use gtk::prelude::*;
use gtk4 as gtk;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    /// Healthy or live.
    Good,
    /// Being pushed.
    Warn,
    /// Muted, clipping.
    Danger,
    /// Resting.
    Neutral,
}

impl Tone {
    const ALL: [Self; 4] = [Self::Good, Self::Warn, Self::Danger, Self::Neutral];

    pub fn class(self) -> &'static str {
        match self {
            Self::Good => "good",
            Self::Warn => "warn",
            Self::Danger => "danger",
            Self::Neutral => "neutral",
        }
    }
}

pub struct Chip {
    root: gtk::Box,
    label: gtk::Label,
}

impl Chip {
    pub fn new() -> Self {
        let root = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        root.add_css_class("chip");
        root.set_valign(gtk::Align::Center);
        root.set_halign(gtk::Align::Start);
        let dot = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        dot.add_css_class("dot");
        dot.set_valign(gtk::Align::Center);
        let label = gtk::Label::new(None);
        root.append(&dot);
        root.append(&label);
        root.set_visible(false);
        Self { root, label }
    }

    /// An empty text hides the chip.
    pub fn set(&self, text: &str, tone: Tone) {
        for t in Tone::ALL {
            if t == tone {
                self.root.add_css_class(t.class());
            } else {
                self.root.remove_css_class(t.class());
            }
        }
        self.label.set_label(text);
        self.root.set_visible(!text.is_empty());
    }

    pub fn root(&self) -> &gtk::Box {
        &self.root
    }
}

impl Default for Chip {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_tone_has_its_own_class() {
        let mut classes: Vec<_> = Tone::ALL.iter().map(|t| t.class()).collect();
        classes.sort_unstable();
        classes.dedup();
        assert_eq!(classes.len(), Tone::ALL.len());
    }
}
