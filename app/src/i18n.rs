use cpui::Ui;
use cpui::i18n::Translations;
use wslc_core::LanguageMode;
use wslc_platform::TrayLabels;

/// Embedded source Fluent catalog (`en-US`).
pub const EN_US_FTL: &str = include_str!("../locales/en-US.ftl");
/// Embedded Simplified Chinese Fluent catalog (`zh-CN`).
pub const ZH_CN_FTL: &str = include_str!("../locales/zh-CN.ftl");

pub const LANG_EN_US: &str = "en-US";
pub const LANG_ZH_CN: &str = "zh-CN";

/// Builds the complete `cpui::i18n::Translations` catalog (`en-US` source + `zh-CN`).
#[must_use]
pub fn build_translations() -> Translations {
    Translations::new()
        .add(LANG_EN_US, EN_US_FTL)
        .add(LANG_ZH_CN, ZH_CN_FTL)
}

/// Installs embedded translations into the global `cpui` catalog.
pub fn init_translations(mode: LanguageMode) {
    build_translations().install();
    let tag = resolve_language_tag(mode);
    let _ = cpui::i18n::set_language(tag);
}

/// Resolves `mode` against the current OS preferred locales (falling back to `"en-US"`).
#[must_use]
pub fn resolve_language_tag(mode: LanguageMode) -> &'static str {
    let system_locales = cpui::preferred_languages();
    resolve_language_tag_from_locales(mode, &system_locales)
}

/// Pure negotiation helper mapping `mode` and ordered locale tags to `"en-US"` or `"zh-CN"`.
#[must_use]
pub fn resolve_language_tag_from_locales(
    mode: LanguageMode,
    system_locales: &[String],
) -> &'static str {
    match mode {
        LanguageMode::EnUs => LANG_EN_US,
        LanguageMode::ZhCn => LANG_ZH_CN,
        LanguageMode::System => {
            for locale in system_locales {
                let normalized = locale.trim().to_ascii_lowercase();
                if normalized.starts_with("zh") {
                    return LANG_ZH_CN;
                }
                if normalized.starts_with("en") {
                    return LANG_EN_US;
                }
            }
            LANG_EN_US
        }
    }
}

/// Switches the active `cpui` UI language and built-in framework locale immediately.
pub fn apply_language(ui: &mut Ui<'_>, mode: LanguageMode) -> &'static str {
    let tag = resolve_language_tag(mode);
    let _ = ui.set_language(tag);
    tag
}

/// Returns matching localized [`TrayLabels`] for the resolved language mode.
#[must_use]
pub fn tray_labels_for(mode: LanguageMode) -> TrayLabels {
    match resolve_language_tag(mode) {
        LANG_ZH_CN => TrayLabels::zh_cn(),
        _ => TrayLabels::en_us(),
    }
}
