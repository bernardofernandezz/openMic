//! Recognising microphones by USB ID and by name.

/// USB vendor ID used by Fifine's own-branded products.
pub const FIFINE_VID: u16 = 0x3142;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    pub brand: Option<&'static str>,
    pub model: Option<&'static str>,
    pub is_fifine: bool,
}

/// (vendor, product, model). Only IDs confirmed by public hardware reports
/// (linux-hardware.org, projects targeting the device). `3142:5060` is left out
/// on purpose: it only calls itself "Fifine Microphone".
const FIFINE_MODELS: &[(u16, u16, &str)] = &[
    (FIFINE_VID, 0x0001, "K670"),
    (FIFINE_VID, 0x0020, "K669"),
    (FIFINE_VID, 0x0031, "K683"),
    (FIFINE_VID, 0x0080, "AmpliGame H6"),
    (FIFINE_VID, 0x0088, "BM88 Pro"),
    (FIFINE_VID, 0x00a8, "AmpliGame A8"),
    (FIFINE_VID, 0x01a8, "AmpliGame AM8 Pro"),
    (FIFINE_VID, 0x0c08, "AmpliGame A8"),
    (FIFINE_VID, 0x0c33, "AmpliGame SC3"),
    (FIFINE_VID, 0x0c88, "AmpliGame SC8"),
    (FIFINE_VID, 0xa010, "AmpliGame AM8"),
    (FIFINE_VID, 0xa601, "AmpliGame A6"),
];

/// Vendor IDs of brands that sell USB microphones or interfaces. Generic audio
/// chip vendors (C-Media, JMTek…) are left out: they say nothing about brand.
const BRANDS: &[(u16, &str)] = &[
    (0x046d, "Logitech"),
    (0xb58e, "Blue"),
    (0x0951, "HyperX"),
    (0x03f0, "HyperX"),
    (0x19f7, "RØDE"),
    (0x1532, "Razer"),
    (0x0fd9, "Elgato"),
    (0x14ed, "Shure"),
    (0x0909, "Audio-Technica"),
    (0x17a0, "Samson"),
    (0x1235, "Focusrite"),
];

const BRAND_NAMES: &[(&str, &str)] = &[
    ("hyperx", "HyperX"),
    ("blue", "Blue"),
    ("yeti", "Blue"),
    ("maono", "Maono"),
    ("tonor", "TONOR"),
    ("razer", "Razer"),
    ("elgato", "Elgato"),
    ("shure", "Shure"),
    ("samson", "Samson"),
    ("audio-technica", "Audio-Technica"),
    ("rode", "RØDE"),
    ("røde", "RØDE"),
    ("trust", "Trust"),
    ("redragon", "Redragon"),
    ("focusrite", "Focusrite"),
    ("scarlett", "Focusrite"),
    ("behringer", "Behringer"),
    ("logitech", "Logitech"),
];

pub fn identify(usb: Option<(u16, u16)>, name: &str) -> Identity {
    let lower = name.to_lowercase();
    let is_fifine = usb.is_some_and(|(v, _)| v == FIFINE_VID) || has_word(&lower, "fifine");
    if is_fifine {
        let model = usb.and_then(|id| {
            FIFINE_MODELS
                .iter()
                .find(|(v, p, _)| (*v, *p) == id)
                .map(|(_, _, m)| *m)
        });
        return Identity {
            brand: Some("FIFINE"),
            model,
            is_fifine,
        };
    }
    let by_name = BRAND_NAMES
        .iter()
        .find(|(k, _)| has_word(&lower, k))
        .map(|(_, b)| *b);
    let by_id = usb.and_then(|(v, _)| BRANDS.iter().find(|(id, _)| *id == v).map(|(_, b)| *b));
    Identity {
        brand: by_name.or(by_id),
        model: None,
        is_fifine,
    }
}

/// Whole-word match, so "Bluetooth" is not a Blue microphone.
fn has_word(text: &str, word: &str) -> bool {
    text.match_indices(word).any(|(i, _)| {
        let before = text[..i].chars().next_back();
        let after = text[i + word.len()..].chars().next();
        !before.is_some_and(char::is_alphabetic) && !after.is_some_and(char::is_alphabetic)
    })
}

/// Parse PipeWire's `device.vendor.id` / `device.product.id` ("0x3142").
pub fn parse_id(s: &str) -> Option<u16> {
    let s = s.trim();
    match s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        Some(h) => u16::from_str_radix(h, 16).ok(),
        None => s.parse().ok(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognises_fifine_by_id_and_by_name() {
        assert!(identify(Some((0x3142, 0x5060)), "whatever").is_fifine);
        assert!(identify(Some((0x0c76, 0x161f)), "FIFINE K669 Microphone").is_fifine);
        assert_eq!(
            identify(Some((0x3142, 0xa010)), "fifine Microphone").model,
            Some("AmpliGame AM8")
        );
        assert!(!identify(Some((0x0c45, 0x6341)), "HD 720P Webcam").is_fifine);
    }

    #[test]
    fn bluetooth_is_not_blue() {
        assert_eq!(identify(None, "Bluetooth headset").brand, None);
        assert_eq!(identify(None, "Blue Yeti").brand, Some("Blue"));
    }

    #[test]
    fn parses_pipewire_ids() {
        assert_eq!(parse_id("0x3142"), Some(0x3142));
        assert_eq!(parse_id("12610"), Some(0x3142));
        assert_eq!(parse_id("zz"), None);
    }
}
