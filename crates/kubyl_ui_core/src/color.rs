/// An sRGB color with channels in `0.0..=1.0`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rgb {
    pub r: f32,
    pub g: f32,
    pub b: f32,
}

impl Rgb {
    pub const BLACK: Rgb = Rgb::new(0.0, 0.0, 0.0);
    pub const WHITE: Rgb = Rgb::new(1.0, 1.0, 1.0);

    pub const fn new(r: f32, g: f32, b: f32) -> Self {
        Self { r, g, b }
    }

    /// `#rrggbb` (the `#` is required).
    pub fn from_hex(text: &str) -> Option<Self> {
        let hex = text.strip_prefix('#')?;
        if hex.len() != 6 || !hex.is_ascii() {
            return None;
        }
        let channel = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16).ok();
        Some(Self::new(
            f32::from(channel(0)?) / 255.0,
            f32::from(channel(2)?) / 255.0,
            f32::from(channel(4)?) / 255.0,
        ))
    }

    pub fn to_hex(self) -> String {
        let byte = |c: f32| (c.clamp(0.0, 1.0) * 255.0).round() as u8;
        format!(
            "#{:02x}{:02x}{:02x}",
            byte(self.r),
            byte(self.g),
            byte(self.b)
        )
    }

    /// Linear interpolation: `amount` 0 is `self`, 1 is `other`.
    pub fn mix(self, other: Rgb, amount: f32) -> Rgb {
        let t = amount.clamp(0.0, 1.0);
        Rgb::new(
            self.r + (other.r - self.r) * t,
            self.g + (other.g - self.g) * t,
            self.b + (other.b - self.b) * t,
        )
    }

    /// WCAG relative luminance.
    pub fn luminance(self) -> f32 {
        let linear = |c: f32| {
            if c <= 0.03928 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * linear(self.r) + 0.7152 * linear(self.g) + 0.0722 * linear(self.b)
    }

    /// WCAG contrast ratio, 1.0 to 21.0.
    pub fn contrast(self, other: Rgb) -> f32 {
        let (a, b) = (self.luminance(), other.luminance());
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    /// Moves `self` toward black or white (whichever `background` contrasts with more) until it
    /// reaches `ratio` against `background`. Colors that already do are returned unchanged.
    pub fn ensure_contrast(self, background: Rgb, ratio: f32) -> Rgb {
        self.ensure_contrast_on(&[background], ratio)
    }

    /// [`Self::ensure_contrast`] against several backgrounds at once (the surfaces a color may
    /// sit on): the ratio must hold against each. Moves toward the end (black or white) that
    /// contrasts more with the worst of them; when neither can reach `ratio`, that end.
    pub fn ensure_contrast_on(self, backgrounds: &[Rgb], ratio: f32) -> Rgb {
        let worst = |color: Rgb| {
            backgrounds
                .iter()
                .map(|background| color.contrast(*background))
                .fold(f32::INFINITY, f32::min)
        };
        if worst(self) >= ratio {
            return self;
        }
        // Not the 0.5 luminance midpoint, where black starts to beat white is about 0.18.
        let target = if worst(Rgb::WHITE) >= worst(Rgb::BLACK) {
            Rgb::WHITE
        } else {
            Rgb::BLACK
        };
        for step in 1..=20 {
            let candidate = self.mix(target, step as f32 / 20.0);
            if worst(candidate) >= ratio {
                return candidate;
            }
        }
        target
    }

    /// Black or white, whichever reads better on `self`.
    pub fn on_color(self) -> Rgb {
        if self.contrast(Rgb::WHITE) >= self.contrast(Rgb::BLACK) {
            Rgb::WHITE
        } else {
            Rgb::BLACK
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_round_trip() {
        assert_eq!(Rgb::from_hex("#7aa2f7").unwrap().to_hex(), "#7aa2f7");
        assert_eq!(Rgb::from_hex("7aa2f7"), None);
        assert_eq!(Rgb::from_hex("#7aa2f"), None);
        assert_eq!(Rgb::from_hex("#7aa2fz"), None);
        assert_eq!(Rgb::from_hex("#ééé"), None);
    }

    #[test]
    fn contrast_extremes() {
        assert!((Rgb::BLACK.contrast(Rgb::WHITE) - 21.0).abs() < 0.01);
        assert!((Rgb::WHITE.contrast(Rgb::WHITE) - 1.0).abs() < 0.01);
    }

    #[test]
    fn ensure_contrast_lifts_low_contrast_colors() {
        let bg = Rgb::from_hex("#1a1b26").unwrap();
        let dim = Rgb::from_hex("#292e42").unwrap();
        assert!(dim.contrast(bg) < 3.0);
        assert!(dim.ensure_contrast(bg, 4.5).contrast(bg) >= 4.5);
        // On a light background the color gets darker.
        let light = Rgb::from_hex("#eeeeee").unwrap();
        let fixed = Rgb::from_hex("#dddddd")
            .unwrap()
            .ensure_contrast(light, 3.0);
        assert!(fixed.luminance() < light.luminance());
        assert!(fixed.contrast(light) >= 3.0);
        // On a mid-gray, black reads better than white even though the gray is "dark".
        let mid = Rgb::from_hex("#888888").unwrap();
        let fixed = Rgb::from_hex("#999999").unwrap().ensure_contrast(mid, 4.5);
        assert!(fixed.luminance() < mid.luminance());
        assert!(fixed.contrast(mid) >= 4.5);
        // Several surfaces: the ratio holds on each of them.
        let surfaces = [
            Rgb::from_hex("#f0f0f0").unwrap(),
            Rgb::from_hex("#c8c8c8").unwrap(),
        ];
        let lifted = Rgb::from_hex("#b0b0b0")
            .unwrap()
            .ensure_contrast_on(&surfaces, 4.5);
        assert!(surfaces.iter().all(|s| lifted.contrast(*s) >= 4.5));
        // Already readable colors don't move.
        assert_eq!(Rgb::WHITE.ensure_contrast(bg, 3.0), Rgb::WHITE);
    }

    #[test]
    fn on_color_picks_the_readable_side() {
        assert_eq!(Rgb::from_hex("#ffd60a").unwrap().on_color(), Rgb::BLACK);
        assert_eq!(Rgb::from_hex("#1a1b26").unwrap().on_color(), Rgb::WHITE);
    }
}
