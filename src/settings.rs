//! What the effects panel keeps between runs: which effects are on and how strong, in `~/.config/memrium/blink.toml`
//! (plain `key = value` lines, so a hand edit works too).

use std::path::PathBuf;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Settings {
    pub mirror: bool,
    pub reactions: bool,
    pub enhance: bool,
    pub enhance_amount: f32,
    pub denoise: bool,
    pub denoise_amount: f32,
    pub fsr: bool,
    pub fsr_amount: f32,
    pub blur: bool,
    pub blur_amount: f32,
    pub light: bool,
    pub light_amount: f32,
}

impl Default for Settings {
    fn default() -> Settings {
        Settings { mirror: true, reactions: true, enhance: true, enhance_amount: 1.0, denoise: true, denoise_amount: 0.75, fsr: true, fsr_amount: 0.9, blur: false, blur_amount: 0.6, light: false, light_amount: 0.5 }
    }
}

fn path() -> PathBuf {
    let base = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config"))).unwrap_or_default();
    base.join("memrium").join("blink.toml")
}

impl Settings {
    pub fn load() -> Settings {
        std::fs::read_to_string(path()).map(|t| Settings::parse(&t)).unwrap_or_default()
    }

    pub fn parse(text: &str) -> Settings {
        let mut s = Settings::default();
        for line in text.lines() {
            let Some((k, v)) = line.split_once('=') else { continue };
            let (k, v) = (k.trim(), v.trim());
            let b = v == "true";
            let f = v.parse::<f32>().ok().map(|x| x.clamp(0.0, 1.0));
            match k {
                "mirror" => s.mirror = b,
                "reactions" => s.reactions = b,
                "enhance" => s.enhance = b,
                "denoise" => s.denoise = b,
                "fsr" => s.fsr = b,
                "blur" => s.blur = b,
                "light" => s.light = b,
                "light_amount" => s.light_amount = f.unwrap_or(s.light_amount),
                "blur_amount" => s.blur_amount = f.unwrap_or(s.blur_amount),
                "enhance_amount" => s.enhance_amount = f.unwrap_or(s.enhance_amount),
                "denoise_amount" => s.denoise_amount = f.unwrap_or(s.denoise_amount),
                "fsr_amount" => s.fsr_amount = f.unwrap_or(s.fsr_amount),
                _ => {}
            }
        }
        s
    }

    pub fn text(&self) -> String {
        format!(
            "# written by Blink's effects panel\nmirror = {}\nreactions = {}\nenhance = {}\nenhance_amount = {:.2}\ndenoise = {}\ndenoise_amount = {:.2}\nfsr = {}\nfsr_amount = {:.2}\nblur = {}\nblur_amount = {:.2}\nlight = {}\nlight_amount = {:.2}\n",
            self.mirror, self.reactions, self.enhance, self.enhance_amount, self.denoise, self.denoise_amount, self.fsr, self.fsr_amount, self.blur, self.blur_amount, self.light, self.light_amount
        )
    }

    pub fn save(&self) {
        let p = path();
        if let Some(dir) = p.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(p, self.text());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips() {
        let s = Settings { mirror: false, reactions: false, enhance: false, enhance_amount: 0.4, denoise: true, denoise_amount: 0.2, fsr: false, fsr_amount: 0.5, blur: true, blur_amount: 0.3, light: true, light_amount: 0.7 };
        assert_eq!(Settings::parse(&s.text()), s);
    }

    #[test]
    fn junk_falls_back_to_defaults() {
        assert_eq!(Settings::parse("what\nfsr_amount = lots\n= 3"), Settings::default());
    }
}
