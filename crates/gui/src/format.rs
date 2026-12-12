//! Numbers the way Brazilians read them: comma decimals, real minus sign.

use openmic_core::params::BandKind;

fn number(v: f32, decimals: usize) -> String {
    let s = format!("{:.*}", decimals, v.abs());
    let negative = v < 0.0 && s.bytes().any(|b| (b'1'..=b'9').contains(&b));
    let s = s.replace('.', ",");
    if negative { format!("\u{2212}{s}") } else { s }
}

pub fn db(v: f32) -> String {
    format!("{} dB", number(v, 1))
}

/// For boosts and cuts, where the direction matters.
pub fn signed_db(v: f32) -> String {
    let n = number(v, 1);
    if v > 0.0 && n != "0,0" {
        format!("+{n} dB")
    } else {
        format!("{n} dB")
    }
}

/// Meter readout: silence has no useful number.
pub fn level(v: f32) -> String {
    if v <= -90.0 {
        "\u{2212}\u{221e} dB".into()
    } else {
        db(v)
    }
}

pub fn hz(v: f32) -> String {
    if v >= 1000.0 {
        let k = v / 1000.0;
        let whole = (k * 10.0).round() / 10.0;
        let decimals = if (k - whole).abs() > 0.004 { 2 } else { 1 };
        format!("{} kHz", number(k, decimals))
    } else {
        format!("{} Hz", number(v, 0))
    }
}

pub fn ms(v: f32) -> String {
    if v >= 1000.0 {
        format!("{} s", number(v / 1000.0, 2))
    } else {
        format!("{} ms", number(v, if v < 10.0 { 1 } else { 0 }))
    }
}

pub fn percent(v: f32) -> String {
    format!("{} %", number(v * 100.0, 0))
}

pub fn ratio(v: f32) -> String {
    format!("{} : 1", number(v, 1))
}

pub fn q(v: f32) -> String {
    number(v, 2)
}

pub fn seconds(v: f32) -> String {
    format!("{} s", number(v, 1))
}

/// Read back what a person typed into a value field: "4,2k", "−3 dB", "80 Hz".
pub fn parse(text: &str) -> Option<f64> {
    let t = text
        .trim()
        .to_lowercase()
        .replace('\u{2212}', "-")
        .replace(',', ".");
    let end = t
        .find(|c: char| !(c.is_ascii_digit() || matches!(c, '-' | '+' | '.')))
        .unwrap_or(t.len());
    let v: f64 = t[..end].parse().ok()?;
    let kilo = t[end..].trim_start().starts_with('k');
    Some(if kilo { v * 1000.0 } else { v })
}

/// "1.200" is how Brazilians write twelve hundred, but "4.2k" and "0.500" are
/// decimals.
fn without_thousands(text: &str) -> String {
    let t = text.trim();
    let end = t
        .find(|c: char| !(c.is_ascii_digit() || matches!(c, '.' | ',')))
        .unwrap_or(t.len());
    let (number, unit) = t.split_at(end);
    let unit_scales = {
        let u = unit.trim().to_lowercase();
        u.starts_with('k') || u == "s"
    };
    let whole = number.split(',').next().unwrap_or_default();
    let mut groups = whole.split('.');
    let first = groups.next().unwrap_or_default();
    let grouped = whole.contains('.')
        && (1..=3).contains(&first.len())
        && !first.starts_with('0')
        && groups.all(|g| g.len() == 3);
    if grouped && !unit_scales {
        number.replace('.', "") + unit
    } else {
        t.to_owned()
    }
}

/// How a parameter is written and typed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unit {
    Db,
    SignedDb,
    Hz,
    Ms,
    Percent,
    Ratio,
    Q,
}

impl Unit {
    pub fn format(self, v: f32) -> String {
        match self {
            Self::Db => db(v),
            Self::SignedDb => signed_db(v),
            Self::Hz => hz(v),
            Self::Ms => ms(v),
            Self::Percent => percent(v),
            Self::Ratio => ratio(v),
            Self::Q => q(v),
        }
    }

    pub fn parse(self, text: &str) -> Option<f32> {
        let v = match self {
            Self::Hz | Self::Ms => parse(&without_thousands(text))?,
            _ => parse(text)?,
        } as f32;
        Some(match self {
            Self::Percent => v / 100.0,
            Self::Ms
                if text.trim_end().ends_with(['s', 'S']) && !text.to_lowercase().contains("ms") =>
            {
                v * 1000.0
            }
            _ => v,
        })
    }
}

pub fn band_kind(k: BandKind) -> &'static str {
    match k {
        BandKind::LowShelf => "Prateleira grave",
        BandKind::Bell => "Sino",
        BandKind::HighShelf => "Prateleira aguda",
        BandKind::Notch => "Corte estreito",
        BandKind::LowPass => "Corta agudos",
        BandKind::HighPass => "Corta graves",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_like_portuguese() {
        assert_eq!(db(-12.34), "\u{2212}12,3 dB");
        assert_eq!(db(-0.01), "0,0 dB");
        assert_eq!(signed_db(3.0), "+3,0 dB");
        assert_eq!(signed_db(0.04), "0,0 dB");
        assert_eq!(hz(80.0), "80 Hz");
        assert_eq!(hz(7500.0), "7,5 kHz");
        assert_eq!(hz(1250.0), "1,25 kHz");
        assert_eq!(ms(0.5), "0,5 ms");
        assert_eq!(ms(1500.0), "1,50 s");
        assert_eq!(level(-120.0), "\u{2212}\u{221e} dB");
    }

    #[test]
    fn units_understand_their_own_output() {
        for (u, v) in [
            (Unit::Ms, 1500.0),
            (Unit::Ms, 180.0),
            (Unit::Percent, 0.9),
            (Unit::Ratio, 3.5),
        ] {
            let back = u.parse(&u.format(v)).unwrap();
            assert!((back - v).abs() < 1e-3, "{u:?} {v} -> {back}");
        }
        assert_eq!(Unit::Ms.parse("0,2s"), Some(200.0));
        for (text, hz) in [
            ("1.200", 1200.0),
            ("1.200 Hz", 1200.0),
            ("12.500,5", 12_500.5),
            ("4.2k", 4200.0),
            ("1.250 kHz", 1250.0),
            ("80.5", 80.5),
            ("0.500", 0.5),
        ] {
            assert_eq!(Unit::Hz.parse(text), Some(hz), "{text}");
        }
        assert_eq!(Unit::Ms.parse("1.500 s"), Some(1500.0));
    }

    #[test]
    fn typed_values_come_back() {
        assert_eq!(parse("4,2 kHz"), Some(4200.0));
        assert_eq!(parse("4.2k"), Some(4200.0));
        assert_eq!(parse("\u{2212}3,5 dB"), Some(-3.5));
        assert_eq!(parse("+6"), Some(6.0));
        assert_eq!(parse("abc"), None);
        for v in [20.0, 440.0, 1000.0, 12_300.0] {
            let back = parse(&hz(v)).unwrap();
            assert!((back - v as f64).abs() < 1.0, "{v} -> {back}");
        }
    }
}
