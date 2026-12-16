//! Dynamic Windows system font loading for 29 languages without startup RAM bloat.

use std::collections::HashSet;
use std::path::Path;

use eframe::egui::{self, FontData, FontDefinitions, FontFamily};

/// Font family group required by a language.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FontGroup {
    LatinCyrillicGreek,
    Japanese,
    Korean,
    SimplifiedChinese,
    TraditionalChinese,
}

impl FontGroup {
    fn font_id(self) -> &'static str {
        match self {
            Self::LatinCyrillicGreek => "win_segoe_ui",
            Self::Japanese => "win_yugothic",
            Self::Korean => "win_malgun",
            Self::SimplifiedChinese => "win_yahei",
            Self::TraditionalChinese => "win_jhenghei",
        }
    }

    fn candidate_paths(self) -> &'static [&'static str] {
        match self {
            Self::LatinCyrillicGreek => &[
                r"C:\Windows\Fonts\segoeui.ttf",
                r"C:\Windows\Fonts\arial.ttf",
            ],
            Self::Japanese => &[
                r"C:\Windows\Fonts\YuGothR.ttc",
                r"C:\Windows\Fonts\meiryo.ttc",
                r"C:\Windows\Fonts\msgothic.ttc",
            ],
            Self::Korean => &[r"C:\Windows\Fonts\malgun.ttf"],
            Self::SimplifiedChinese => &[
                r"C:\Windows\Fonts\msyh.ttc",
                r"C:\Windows\Fonts\simsun.ttc",
            ],
            Self::TraditionalChinese => &[
                r"C:\Windows\Fonts\msjh.ttc",
                r"C:\Windows\Fonts\mingliu.ttc",
            ],
        }
    }
}

/// Manages on-demand loading of Windows system fonts into `egui::Context`.
pub struct FontManager {
    loaded: HashSet<FontGroup>,
    cjk_dropdown_loaded: bool,
    defs: FontDefinitions,
}

impl Default for FontManager {
    fn default() -> Self {
        Self::new()
    }
}

impl FontManager {
    pub fn new() -> Self {
        Self {
            loaded: HashSet::new(),
            cjk_dropdown_loaded: false,
            defs: FontDefinitions::default(),
        }
    }

    /// Ensure the font required for `group` is loaded and applied to `ctx`.
    pub fn ensure_font_group(&mut self, ctx: &egui::Context, group: FontGroup) {
        if self.loaded.contains(&group) {
            return;
        }
        if self.load_group_into_defs(group) {
            ctx.set_fonts(self.defs.clone());
        }
        self.loaded.insert(group);
    }

    /// Dynamically register all CJK fallback fonts when the Language dropdown is opened.
    pub fn ensure_cjk_for_dropdown(&mut self, ctx: &egui::Context) {
        if self.cjk_dropdown_loaded {
            return;
        }
        let mut changed = false;
        for group in [
            FontGroup::LatinCyrillicGreek,
            FontGroup::Japanese,
            FontGroup::Korean,
            FontGroup::SimplifiedChinese,
            FontGroup::TraditionalChinese,
        ] {
            if !self.loaded.contains(&group) {
                changed |= self.load_group_into_defs(group);
                self.loaded.insert(group);
            }
        }
        if changed {
            ctx.set_fonts(self.defs.clone());
        }
        self.cjk_dropdown_loaded = true;
    }

    /// Release unused secondary CJK font data when minimizing to tray to reduce RAM.
    pub fn trim_unused(&mut self, ctx: &egui::Context, keep: FontGroup) {
        if !self.cjk_dropdown_loaded && self.loaded.len() <= 1 {
            return;
        }
        self.loaded.clear();
        self.cjk_dropdown_loaded = false;
        self.defs = FontDefinitions::default();
        self.ensure_font_group(ctx, keep);
    }

    fn load_group_into_defs(&mut self, group: FontGroup) -> bool {
        for path_str in group.candidate_paths() {
            let path = Path::new(path_str);
            if let Ok(bytes) = std::fs::read(path) {
                let id = group.font_id().to_string();
                self.defs
                    .font_data
                    .insert(id.clone(), std::sync::Arc::new(FontData::from_owned(bytes)));

                if group == FontGroup::LatinCyrillicGreek {
                    if let Some(prop) = self.defs.families.get_mut(&FontFamily::Proportional) {
                        prop.insert(0, id.clone());
                    }
                } else if let Some(prop) = self.defs.families.get_mut(&FontFamily::Proportional) {
                    prop.push(id.clone());
                }
                if let Some(mono) = self.defs.families.get_mut(&FontFamily::Monospace) {
                    mono.push(id);
                }
                return true;
            }
        }
        false
    }
}
