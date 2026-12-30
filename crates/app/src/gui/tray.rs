//! The tray icon, its menu and its tooltip (spec §8, docs/implementation.md
//! "app: GUI").
//!
//! The icon is drawn by `icon.rs`; this module only decides *what* to draw and
//! which texts the menu and tooltip carry.

use chrono::{DateTime, Local, Utc};
use seatswap_core::api::{Limit, LimitKind, LoadLevel, Usage};
use seatswap_core::engine::AccountView;
use seatswap_core::paths::AppPaths;
use seatswap_core::store::{
    IconLimit, IconText, LoginState, Settings, TrayColorMode, TrayGaugeConfig, TrayProvider,
    TrayText,
};
use tauri::image::Image;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Manager};

use super::format;
use super::providers_rt::{CodexLoginState, CodexLoginView, TrayProviderView};
use super::worker::{LiveView, Snapshot};
use super::GuiState;
use crate::icon::{self, IconSpec};

/// The grey of the unknown ring (`#555b66`).
const GREY: [u8; 3] = [0x55, 0x5b, 0x66];
/// The single tray icon ID.
const TRAY_ID: &str = "seatswap";
/// Pixel height (and single-gauge width) of the image handed to the platform.
const ICON_SIZE: u32 = 44;
/// Transparent horizontal gap between adjacent gauges in the connected strip.
pub(crate) const STRIP_GAP: u32 = 6;
/// The longest tooltip the platform shows in full, in UTF-16 units. Windows
/// cuts a tray tooltip without notice at 128 units including the closing NUL.
#[cfg(windows)]
const TOOLTIP_LIMIT: Option<usize> = Some(127);
#[cfg(not(windows))]
const TOOLTIP_LIMIT: Option<usize> = None;

fn active_view(views: &[AccountView]) -> Option<&AccountView> {
    views.iter().find(|view| view.is_active)
}

fn tray_provider(snapshot: &Snapshot, provider: TrayProvider) -> Option<&TrayProviderView> {
    snapshot
        .tray_providers
        .iter()
        .find(|view| view.provider == provider)
}

/// Whether Claude Code is found on this machine: its config folder exists, or
/// seatswap already knows an account or a live login.
pub(crate) fn claude_found(snapshot: &Snapshot) -> bool {
    !snapshot.claude_not_set_up
        || !snapshot.views.is_empty()
        || !matches!(snapshot.live, LiveView::NoLogin)
}

fn provider_found(provider: TrayProvider, snapshot: &Snapshot) -> bool {
    match provider {
        TrayProvider::Claude => claude_found(snapshot),
        other => tray_provider(snapshot, other).is_some_and(|view| view.found),
    }
}

/// The toolbar gauges to show right now, in the user's configured order,
/// filtered to enabled + found providers. When settings cannot be read or an
/// app error leaves no configured gauge visible, keeps 1 fallback Claude gauge
/// so errors remain reachable from the tray.
pub(crate) fn desired_gauges(snapshot: &Snapshot) -> Vec<TrayGaugeConfig> {
    let fallback = || {
        vec![TrayGaugeConfig {
            provider: TrayProvider::Claude,
            enabled: true,
            color: TrayColorMode::Provider,
        }]
    };
    let Some(settings) = &snapshot.settings else {
        return fallback();
    };
    let gauges: Vec<TrayGaugeConfig> = settings
        .tray_gauges
        .iter()
        .filter(|entry| entry.enabled && provider_found(entry.provider, snapshot))
        .take(TrayProvider::ALL.len())
        .cloned()
        .collect();
    if gauges.is_empty() && snapshot.error.is_some() {
        return fallback();
    }
    gauges
}

/// Lighter tint of a load level used for the 5h split-ring extension when both
/// limits share the same load colour or the weekly arc is below 2 % (spec §8.1).
fn session_extension_tint(level: LoadLevel) -> [u8; 3] {
    match level {
        LoadLevel::Fine => [0x86, 0xef, 0xac],
        LoadLevel::Close => [0xfd, 0xe0, 0x47],
        LoadLevel::Critical | LoadLevel::Locked => [0xfc, 0xa5, 0xa5],
    }
}

fn disc_color(provider: TrayProvider, mode: TrayColorMode, account_color: Option<&str>) -> [u8; 3] {
    match mode {
        TrayColorMode::Provider => format::parse_color(provider.brand_color()).unwrap_or(GREY),
        TrayColorMode::Account => account_color.and_then(format::parse_color).unwrap_or(GREY),
    }
}

type RingArc = (f64, [u8; 3]);

fn split_ring(
    icon_limit: IconLimit,
    chosen: Option<&Limit>,
    week: Option<&Limit>,
) -> (Option<RingArc>, Option<RingArc>) {
    match (icon_limit, chosen, week) {
        (IconLimit::Binding, Some(session), Some(week))
            if session.kind == LimitKind::Session && session.percent > week.percent =>
        {
            let week_color = format::parse_color(week.level().color()).unwrap_or(GREY);
            let session_base_color = format::parse_color(session.level().color()).unwrap_or(GREY);
            let ext_color = if session_base_color != week_color && week.percent >= 2.0 {
                session_base_color
            } else {
                session_extension_tint(session.level())
            };
            (
                Some((week.percent, week_color)),
                Some((session.percent, ext_color)),
            )
        }
        _ => {
            let ring = chosen.map(|limit| {
                let level_color = format::parse_color(limit.level().color()).unwrap_or(GREY);
                (limit.percent, level_color)
            });
            (ring, None)
        }
    }
}

fn whole_account_spec(
    abbr: &str,
    account_color: [u8; 3],
    usage: Option<&Usage>,
    settings: &Settings,
) -> IconSpec {
    let limit = usage.and_then(|usage| match settings.icon_limit {
        IconLimit::Binding => usage.binding(),
        IconLimit::Session => usage.session(),
        IconLimit::Week => usage.weekly_all(),
    });
    let (ring, ring_extension) = split_ring(
        settings.icon_limit,
        limit,
        usage.and_then(Usage::weekly_all),
    );
    let text = match settings.icon_text {
        IconText::Letters => abbr.to_string(),
        IconText::Percent => {
            limit.map_or_else(|| abbr.to_string(), |limit| icon_percent(limit.percent))
        }
    };
    IconSpec {
        text,
        account_color,
        ring,
        ring_extension,
        locked: limit.is_some_and(|limit| limit.percent >= 100.0),
        monochrome: false,
    }
}

fn gemini_limits(usage: &Usage) -> (Option<&Limit>, Option<&Limit>) {
    let session = usage
        .limits
        .iter()
        .find(|limit| limit.kind == LimitKind::Session && limit.model.as_deref() == Some("Gemini"));
    let week = usage.limits.iter().find(|limit| {
        limit.kind == LimitKind::WeeklyScoped && limit.model.as_deref() == Some("Gemini")
    });
    (session, week)
}

fn gemini_binding(usage: &Usage) -> Option<&Limit> {
    let (session, week) = gemini_limits(usage);
    match (session, week) {
        (Some(session), Some(week)) => {
            if session.percent > week.percent {
                Some(session)
            } else {
                Some(week)
            }
        }
        (Some(session), None) => Some(session),
        (None, Some(week)) => Some(week),
        (None, None) => None,
    }
}

fn monthly_credits_limit(usage: &Usage) -> Option<&Limit> {
    usage
        .limits
        .iter()
        .find(|limit| matches!(&limit.kind, LimitKind::Other(name) if name == "monthly_credits"))
}

/// The icon for one configured toolbar gauge (Claude, Google, Codex, or Ollama).
pub(crate) fn provider_icon_spec(gauge: &TrayGaugeConfig, snapshot: &Snapshot) -> IconSpec {
    let Some(settings) = snapshot.settings.as_ref() else {
        return IconSpec {
            text: "?".to_string(),
            account_color: GREY,
            ring: None,
            ring_extension: None,
            locked: false,
            monochrome: false,
        };
    };
    match gauge.provider {
        TrayProvider::Claude => match active_view(&snapshot.views) {
            Some(view) => {
                let color = disc_color(TrayProvider::Claude, gauge.color, Some(&view.color));
                whole_account_spec(&view.abbr, color, view.usage.as_ref(), settings)
            }
            None => IconSpec {
                text: "?".to_string(),
                account_color: if snapshot.error.is_some() {
                    GREY
                } else {
                    disc_color(TrayProvider::Claude, gauge.color, None)
                },
                ring: None,
                ring_extension: None,
                locked: false,
                monochrome: false,
            },
        },
        TrayProvider::Codex => {
            let view = tray_provider(snapshot, TrayProvider::Codex);
            let abbr = view.map(|v| v.abbr.as_str()).unwrap_or("OA");
            let color = disc_color(
                TrayProvider::Codex,
                gauge.color,
                view.and_then(|v| v.account_color.as_deref()),
            );
            whole_account_spec(abbr, color, view.and_then(|v| v.usage.as_ref()), settings)
        }
        TrayProvider::Google => {
            let view = tray_provider(snapshot, TrayProvider::Google);
            let abbr = view.map(|v| v.abbr.as_str()).unwrap_or("GO");
            let color = disc_color(
                TrayProvider::Google,
                gauge.color,
                view.and_then(|v| v.account_color.as_deref()),
            );
            let usage = view.and_then(|v| v.usage.as_ref());
            let (session, week) = usage.map(gemini_limits).unwrap_or((None, None));
            let chosen = match settings.icon_limit {
                IconLimit::Binding => usage.and_then(gemini_binding),
                IconLimit::Session => session,
                IconLimit::Week => week,
            };
            let (ring, ring_extension) = split_ring(settings.icon_limit, chosen, week);
            let text = match settings.icon_text {
                IconText::Letters => abbr.to_string(),
                IconText::Percent => {
                    chosen.map_or_else(|| abbr.to_string(), |limit| icon_percent(limit.percent))
                }
            };
            IconSpec {
                text,
                account_color: color,
                ring,
                ring_extension,
                locked: chosen.is_some_and(|limit| limit.percent >= 100.0),
                monochrome: false,
            }
        }
        TrayProvider::Ollama => {
            let view = tray_provider(snapshot, TrayProvider::Ollama);
            let abbr = view.map(|v| v.abbr.as_str()).unwrap_or("OL");
            let color = disc_color(
                TrayProvider::Ollama,
                gauge.color,
                view.and_then(|v| v.account_color.as_deref()),
            );
            if view.is_some_and(|v| v.not_running) {
                return IconSpec {
                    text: abbr.to_string(),
                    account_color: color,
                    ring: None,
                    ring_extension: None,
                    locked: false,
                    monochrome: false,
                };
            }
            let usage = view.and_then(|v| v.usage.as_ref());
            if let Some(monthly) = usage.and_then(monthly_credits_limit) {
                let level_color = format::parse_color(monthly.level().color()).unwrap_or(GREY);
                let text = match settings.icon_text {
                    IconText::Letters => abbr.to_string(),
                    IconText::Percent => icon_percent(monthly.percent),
                };
                return IconSpec {
                    text,
                    account_color: color,
                    ring: Some((monthly.percent, level_color)),
                    ring_extension: None,
                    locked: monthly.percent >= 100.0,
                    monochrome: false,
                };
            }
            whole_account_spec(abbr, color, usage, settings)
        }
    }
}

/// Render all visible gauges side-by-side into one horizontal RGBA strip in
/// exact configured left-to-right order.
pub(crate) fn render_gauge_strip(
    gauges: &[TrayGaugeConfig],
    snapshot: &Snapshot,
) -> (Vec<u8>, u32, u32) {
    let specs: Vec<IconSpec> = gauges
        .iter()
        .map(|gauge| provider_icon_spec(gauge, snapshot))
        .collect();
    icon::render_strip(&specs, ICON_SIZE, STRIP_GAP)
}

#[cfg(not(windows))]
fn render_platform_tray_image(
    gauges: &[TrayGaugeConfig],
    snapshot: &Snapshot,
) -> (Vec<u8>, u32, u32) {
    render_gauge_strip(gauges, snapshot)
}

/// Win32 `Shell_NotifyIconW` forces every `HICON` into a square
/// `SM_CXSMICON × SM_CYSMICON` slot, squashing a wide multi-gauge strip; draw
/// the first ordered visible gauge at full square resolution while keeping all
/// visible gauges in the unified tooltip and right-click menu.
#[cfg(windows)]
fn render_platform_tray_image(
    gauges: &[TrayGaugeConfig],
    snapshot: &Snapshot,
) -> (Vec<u8>, u32, u32) {
    render_gauge_strip(&gauges[..gauges.len().min(1)], snapshot)
}

/// The Claude icon for the live account in account-colour mode and the
/// `iconLimit` / `iconText` settings.
#[cfg(test)]
pub(crate) fn icon_spec(views: &[AccountView], settings: Option<&Settings>) -> IconSpec {
    let (Some(view), Some(settings)) = (active_view(views), settings) else {
        return IconSpec {
            text: "?".to_string(),
            account_color: GREY,
            ring: None,
            ring_extension: None,
            locked: false,
            monochrome: false,
        };
    };
    let color = format::parse_color(&view.color).unwrap_or(GREY);
    whole_account_spec(&view.abbr, color, view.usage.as_ref(), settings)
}

/// The ring's percent as the disc's text (`iconText` `percent`): the whole
/// percent, and 100 (or more) as `99`, so the disc never holds three digits
/// (owner, 18 Nov 2026). A full limit still shows: the ring is closed and the
/// lock badge is drawn.
fn icon_percent(percent: f64) -> String {
    debug_assert!(percent >= 0.0, "a usage percent is never negative");
    let whole = percent.round();
    if whole >= 100.0 {
        "99".to_string()
    } else {
        format!("{whole:.0}")
    }
}

fn format_tray_text(
    limit: Option<&Limit>,
    settings: Option<&Settings>,
    now: DateTime<Utc>,
) -> String {
    let Some(settings) = settings else {
        return String::new();
    };
    if settings.tray_text == TrayText::Off {
        return String::new();
    }
    let Some(limit) = limit else {
        return String::new();
    };
    let percent = format::percent(limit.percent);
    if settings.tray_text == TrayText::PercentReset {
        if let Some(resets_at) = limit.resets_at {
            return format!(
                "{percent} · {}",
                format::format_reset_at(resets_at, now, &Local)
            );
        }
    }
    percent
}

/// The label next to one provider's tray icon (`trayText`).
pub(crate) fn provider_tray_text(
    provider: TrayProvider,
    snapshot: &Snapshot,
    now: DateTime<Utc>,
) -> String {
    let limit = match provider {
        TrayProvider::Claude => active_view(&snapshot.views)
            .and_then(|view| view.usage.as_ref())
            .and_then(Usage::binding),
        TrayProvider::Codex => tray_provider(snapshot, TrayProvider::Codex)
            .and_then(|view| view.usage.as_ref())
            .and_then(Usage::binding),
        TrayProvider::Google => tray_provider(snapshot, TrayProvider::Google)
            .and_then(|view| view.usage.as_ref())
            .and_then(gemini_binding),
        TrayProvider::Ollama => {
            let view = tray_provider(snapshot, TrayProvider::Ollama);
            if view.is_some_and(|v| v.not_running) {
                None
            } else {
                view.and_then(|v| v.usage.as_ref())
                    .and_then(|usage| monthly_credits_limit(usage).or_else(|| usage.binding()))
            }
        }
    };
    format_tray_text(limit, snapshot.settings.as_ref(), now)
}

/// The label next to the connected tray strip (`trayText`): non-empty
/// per-provider labels in configured left-to-right order, separated by `"  "`.
pub(crate) fn combined_tray_text(
    gauges: &[TrayGaugeConfig],
    snapshot: &Snapshot,
    now: DateTime<Utc>,
) -> String {
    gauges
        .iter()
        .map(|gauge| provider_tray_text(gauge.provider, snapshot, now))
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join("  ")
}

/// The label next to the Claude tray icon (`trayText`).
#[cfg(test)]
pub(crate) fn tray_text(
    views: &[AccountView],
    settings: Option<&Settings>,
    now: DateTime<Utc>,
) -> String {
    let limit = active_view(views)
        .and_then(|view| view.usage.as_ref())
        .and_then(Usage::binding);
    format_tray_text(limit, settings, now)
}

/// One account's menu item text:
/// `AC  Acme   97 % · 1h12m` and `✓` for the live account;
/// `AC  Acme   logged out` when the stored login ended.
pub(crate) fn menu_text(view: &AccountView, now: DateTime<Utc>) -> String {
    let mut text = format!("{}  {}", view.abbr, view.label);
    if view.login_state == LoginState::LoggedOut {
        text.push_str("   logged out");
    } else if let Some(limit) = view.usage.as_ref().and_then(Usage::binding) {
        text.push_str(&format!("   {} %", format::integer_percent(limit.percent)));
        if let Some(resets_at) = limit.resets_at {
            text.push_str(" · ");
            text.push_str(&format::format_reset_at(resets_at, now, &Local));
        }
    } else {
        text.push_str("   no usage");
    }
    if view.is_active {
        text.push_str(" ✓");
    }
    text
}

/// One saved Codex login's menu item text:
/// `OA  OpenAI   48 % · Mon 02:00 ✓` on the live login.
pub(crate) fn codex_menu_text(login: &CodexLoginView, now: DateTime<Utc>) -> String {
    let mut text = format!("{}  {}", login.abbr, login.label);
    if login.state == CodexLoginState::Expired {
        text.push_str("   expired");
    } else if let Some(limit) = login.usage.as_ref().and_then(Usage::binding) {
        text.push_str(&format!("   {} %", format::integer_percent(limit.percent)));
        if let Some(resets_at) = limit.resets_at {
            text.push_str(" · ");
            text.push_str(&format::format_reset_at(resets_at, now, &Local));
        }
    } else {
        text.push_str("   no usage");
    }
    if login.live {
        text.push_str(" ✓");
    }
    text
}

/// `text` if it has at most `max_units` UTF-16 units; otherwise its longest
/// prefix that, with "…" appended, has at most `max_units` units. Never splits
/// a character.
fn fit_tooltip(text: &str, max_units: usize) -> String {
    if text.encode_utf16().count() <= max_units {
        return text.to_string();
    }
    let budget = max_units.saturating_sub('…'.len_utf16());
    let mut used = 0;
    let mut end = 0;
    for (index, character) in text.char_indices() {
        used += character.len_utf16();
        if used > budget {
            break;
        }
        end = index + character.len_utf8();
    }
    format!("{}…", &text[..end])
}

/// The tooltip as handed to the tray: [`combined_tooltip`], cut to
/// [`TOOLTIP_LIMIT`] where the platform has one, so the cut is visible ("…")
/// and never splits a character.
fn combined_tray_tooltip(
    gauges: &[TrayGaugeConfig],
    snapshot: &Snapshot,
    now: DateTime<Utc>,
) -> String {
    let text = combined_tooltip(gauges, snapshot, now);
    match TOOLTIP_LIMIT {
        Some(max_units) => fit_tooltip(&text, max_units),
        None => text,
    }
}

fn claude_account_tooltip(snapshot: &Snapshot, now: DateTime<Utc>) -> String {
    match active_view(&snapshot.views) {
        Some(view) => match &view.usage {
            Some(usage) => format::account_tray_tooltip(&view.abbr, &view.label, usage, now),
            None => format!("{} · {} — no usage yet", view.abbr, view.label),
        },
        None => match &snapshot.live {
            LiveView::Unknown { email, org_name } => format!(
                "seatswap — new login: {}",
                email
                    .as_deref()
                    .or(org_name.as_deref())
                    .unwrap_or("unknown")
            ),
            _ => "seatswap — no live account".to_string(),
        },
    }
}

/// Multi-line hover tooltip for one toolbar gauge provider.
pub(crate) fn provider_tooltip(
    provider: TrayProvider,
    snapshot: &Snapshot,
    now: DateTime<Utc>,
) -> String {
    match provider {
        TrayProvider::Claude => {
            if let Some(error) = &snapshot.error {
                return format!("seatswap — {error}");
            }
            claude_account_tooltip(snapshot, now)
        }
        TrayProvider::Codex => {
            let view = tray_provider(snapshot, TrayProvider::Codex);
            let abbr = view.map(|v| v.abbr.as_str()).unwrap_or("OA");
            let label = view.map(|v| v.label.as_str()).unwrap_or("OpenAI");
            if let Some(usage) = view.and_then(|v| v.usage.as_ref()) {
                format::account_tray_tooltip(abbr, label, usage, now)
            } else if let Some(error) = view.and_then(|v| v.error.as_deref()) {
                format!("{abbr} · {label} — {error}")
            } else {
                format!("{abbr} · {label} — no usage yet")
            }
        }
        TrayProvider::Google => {
            let view = tray_provider(snapshot, TrayProvider::Google);
            let abbr = view.map(|v| v.abbr.as_str()).unwrap_or("GO");
            let label = view.map(|v| v.label.as_str()).unwrap_or("Google");
            format::google_tray_tooltip(
                abbr,
                label,
                view.and_then(|v| v.usage.as_ref()),
                view.is_some_and(|v| v.can_connect),
                view.and_then(|v| v.error.as_deref()),
                now,
            )
        }
        TrayProvider::Ollama => {
            let view = tray_provider(snapshot, TrayProvider::Ollama);
            let abbr = view.map(|v| v.abbr.as_str()).unwrap_or("OL");
            let label = view.map(|v| v.label.as_str()).unwrap_or("Ollama");
            format::ollama_tray_tooltip(
                abbr,
                label,
                view.and_then(|v| v.usage.as_ref()),
                view.and_then(|v| v.credits.as_ref()),
                view.is_some_and(|v| v.not_running),
                view.and_then(|v| v.error.as_deref()),
                now,
            )
        }
    }
}

/// Unified hover tooltip across all visible gauges in configured left-to-right
/// order, separated by blank lines (`"\n\n"`).
pub(crate) fn combined_tooltip(
    gauges: &[TrayGaugeConfig],
    snapshot: &Snapshot,
    now: DateTime<Utc>,
) -> String {
    if gauges.is_empty() {
        return String::new();
    }
    if let Some(error) = &snapshot.error {
        if gauges.len() == 1 && gauges[0].provider == TrayProvider::Claude {
            return format!("seatswap — {error}");
        }
        let mut parts = Vec::with_capacity(gauges.len() + 1);
        parts.push(format!("seatswap — {error}"));
        for gauge in gauges {
            let block = match gauge.provider {
                TrayProvider::Claude => claude_account_tooltip(snapshot, now),
                other => provider_tooltip(other, snapshot, now),
            };
            parts.push(block);
        }
        return parts.join("\n\n");
    }
    gauges
        .iter()
        .map(|gauge| provider_tooltip(gauge.provider, snapshot, now))
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// The tooltip of the live Claude account, or the startup error so it can be
/// read without opening the panel.
#[cfg(test)]
pub(crate) fn tooltip(snapshot: &Snapshot, now: DateTime<Utc>) -> String {
    provider_tooltip(TrayProvider::Claude, snapshot, now)
}

/// The single live toolbar tray icon (`TRAY_ID`) and its currently applied menu.
struct TraySlot {
    tray: TrayIcon,
    menu: AppliedMenu,
}

/// The single connected toolbar tray icon owned by `GuiState`.
pub(crate) struct TraySlots {
    slot: Option<TraySlot>,
    /// True while a Linux `StatusNotifierWatcher` bus watch is waiting for the
    /// desktop's tray to appear, so we never register duplicate watches.
    watching_for_tray: bool,
}

impl TraySlots {
    pub(crate) fn new() -> TraySlots {
        TraySlots {
            slot: None,
            watching_for_tray: false,
        }
    }

    #[cfg(target_os = "linux")]
    fn is_watching(&self) -> bool {
        self.watching_for_tray
    }
}

/// Create the connected toolbar tray icon from the current snapshot. Without a
/// tray to show it in (on Linux: no StatusNotifierWatcher, because the desktop
/// has no tray support or its panel starts after seatswap at login), seatswap
/// keeps running and says so; the pop-up stays reachable with `seatswap panel`,
/// and the icon is created as soon as a tray appears.
pub(crate) fn start(app: &AppHandle) {
    // Register the menu event handler once for the tray icon.
    app.on_menu_event(|app, event| menu_event(app, event.id().as_ref()));
    if let Err(error) = try_build(app) {
        begin_waiting_for_tray(app, &error);
    }
}

fn begin_waiting_for_tray(app: &AppHandle, error: &str) {
    let Some(state) = app.try_state::<GuiState>() else {
        return;
    };
    {
        let mut slots = super::lock(&state.tray);
        if slots.watching_for_tray {
            return;
        }
        slots.watching_for_tray = true;
    }
    let message = no_tray_message(error);
    eprintln!("seatswap: {message}");
    let paths = state.app.clone();
    wait_for_a_tray(app, &paths, message);
}

fn no_tray_message(error: &str) -> String {
    format!(
        "no system tray to show the icon in ({error}). The icon appears as soon as the \
         desktop's tray runs (on GNOME it needs the AppIndicator extension); until then \
         `seatswap panel` opens the pop-up"
    )
}

fn try_build(app: &AppHandle) -> Result<(), String> {
    let state = app
        .try_state::<GuiState>()
        .ok_or_else(|| "the app state is missing".to_string())?;
    let snapshot = state.snapshot()?;
    let mut slots = super::lock(&state.tray);
    sync_slots(app, &mut slots, &snapshot)?;
    slots.watching_for_tray = false;
    Ok(())
}

/// Watch the session bus for the StatusNotifierWatcher and create the icons
/// when it appears. Once the icons exist, ksni registers them again by itself
/// whenever the watcher restarts.
///
/// At login the desktop starts its tray and seatswap at the same moment
/// (Cinnamon: `xapp-sn-watcher` and the autostart entry, same second), so the
/// first try often comes too early. The notification is therefore shown only
/// when no tray has appeared after [`TRAY_GRACE`].
#[cfg(target_os = "linux")]
fn wait_for_a_tray(app: &AppHandle, paths: &AppPaths, message: String) {
    use gtk::{gio, glib};
    use std::sync::{Arc, Mutex};

    // Holds the watch id (`gio::bus_watch_name` returns it after the closure exists).
    let watch = Arc::new(Mutex::new(None));
    let appeared_watch = Arc::clone(&watch);
    let appeared_app = app.clone();
    let id = gio::bus_watch_name(
        gio::BusType::Session,
        STATUS_NOTIFIER_WATCHER,
        gio::BusNameWatcherFlags::NONE,
        move |_, _, _| match try_build(&appeared_app) {
            Ok(()) => {
                eprintln!("seatswap: a system tray appeared; the icon is shown");
                if let Some(id) = super::lock(&appeared_watch).take() {
                    gio::bus_unwatch_name(id);
                }
            }
            Err(error) => eprintln!("seatswap: tray icon: {error}"),
        },
        |_, _| {},
    );
    *super::lock(&watch) = Some(id);

    let app = app.clone();
    let paths = paths.clone();
    glib::timeout_add_local_once(TRAY_GRACE, move || {
        let still_waiting = app
            .try_state::<GuiState>()
            .is_some_and(|state| super::lock(&state.tray).is_watching());
        if still_waiting {
            super::notify::send_error(&paths, &message);
        }
    });
}

/// Elsewhere the tray is part of the system; there is nothing to wait for, so
/// the user is told at once.
#[cfg(not(target_os = "linux"))]
fn wait_for_a_tray(_app: &AppHandle, paths: &AppPaths, message: String) {
    super::notify::send_error(paths, &message);
}

/// The D-Bus name of the tray host registry on Linux (StatusNotifierItem spec).
#[cfg(target_os = "linux")]
const STATUS_NOTIFIER_WATCHER: &str = "org.kde.StatusNotifierWatcher";

/// How long seatswap waits for a tray at startup before it notifies that there
/// is none. At login on Linux Mint the tray came up within the same second as
/// seatswap (2026-11-11); 30 s leaves room for a slow, busy login.
#[cfg(target_os = "linux")]
const TRAY_GRACE: std::time::Duration = std::time::Duration::from_secs(30);

fn build_slot(
    app: &AppHandle,
    gauges: &[TrayGaugeConfig],
    snapshot: &Snapshot,
    now: DateTime<Utc>,
) -> Result<TraySlot, String> {
    let entries = combined_menu_entries(gauges, snapshot, now);
    let menu = build_menu(app, &entries).map_err(|error| error.to_string())?;
    let (rgba, width, height) = render_platform_tray_image(gauges, snapshot);
    let image = Image::new_owned(rgba, width, height);
    let title = combined_tray_text(gauges, snapshot, now);
    let mut builder = TrayIconBuilder::with_id(TRAY_ID)
        .menu(&menu)
        .tooltip(combined_tray_tooltip(gauges, snapshot, now))
        .icon(image)
        .show_menu_on_left_click(false)
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                if let Err(error) = super::panel::toggle(tray.app_handle()) {
                    eprintln!("seatswap: panel: {error}");
                }
            }
        });
    if !title.is_empty() {
        builder = builder.title(title);
    }
    let tray = builder.build(app).map_err(|error| error.to_string())?;
    Ok(TraySlot {
        tray,
        menu: AppliedMenu { entries, menu },
    })
}

fn update_slot(
    slot: &mut TraySlot,
    gauges: &[TrayGaugeConfig],
    snapshot: &Snapshot,
    now: DateTime<Utc>,
) {
    let (rgba, width, height) = render_platform_tray_image(gauges, snapshot);
    let image = Image::new_owned(rgba, width, height);
    if let Err(error) = slot.tray.set_icon(Some(image)) {
        eprintln!("seatswap: tray icon: {error}");
    }
    if let Err(error) = slot
        .tray
        .set_tooltip(Some(combined_tray_tooltip(gauges, snapshot, now)))
    {
        eprintln!("seatswap: tray tooltip: {error}");
    }
    let title = combined_tray_text(gauges, snapshot, now);
    let empty = title.is_empty();
    if let Err(error) = slot
        .tray
        .set_title(if empty { None::<String> } else { Some(title) })
    {
        eprintln!("seatswap: tray title: {error}");
    }
    let entries = combined_menu_entries(gauges, snapshot, now);
    if let Err(error) = apply_menu(&slot.tray, &mut slot.menu, entries) {
        eprintln!("seatswap: tray menu: {error}");
    }
}

fn sync_slots(app: &AppHandle, slots: &mut TraySlots, snapshot: &Snapshot) -> Result<(), String> {
    let desired = desired_gauges(snapshot);
    if desired.is_empty() {
        if slots.slot.take().is_some() {
            let _ = app.remove_tray_by_id(TRAY_ID);
        }
        return Ok(());
    }
    let now = Utc::now();
    if let Some(slot) = slots.slot.as_mut() {
        update_slot(slot, &desired, snapshot, now);
    } else {
        slots.slot = Some(build_slot(app, &desired, snapshot, now)?);
    }
    Ok(())
}

/// Sync the connected toolbar tray strip from a new snapshot.
pub(crate) fn update(app: &AppHandle, snapshot: &Snapshot) {
    let state = app.state::<GuiState>();
    let failed_first = {
        let mut slots = super::lock(&state.tray);
        if slots.watching_for_tray {
            return;
        }
        match sync_slots(app, &mut slots, snapshot) {
            Ok(()) => None,
            Err(error) if slots.slot.is_none() => Some(error),
            Err(error) => {
                eprintln!("seatswap: tray: {error}");
                None
            }
        }
    };
    if let Some(error) = failed_first {
        begin_waiting_for_tray(app, &error);
    }
}

/// One line of a tray menu: a clickable item, a disabled info line, or a
/// separator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum MenuEntry {
    Item { id: String, text: String },
    Info { id: String, text: String },
    Separator,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EntryLayout<'a> {
    Item(&'a str),
    Info(&'a str),
    Separator,
}

impl MenuEntry {
    fn item(id: impl Into<String>, text: impl Into<String>) -> MenuEntry {
        MenuEntry::Item {
            id: id.into(),
            text: text.into(),
        }
    }

    fn info(id: impl Into<String>, text: impl Into<String>) -> MenuEntry {
        MenuEntry::Info {
            id: id.into(),
            text: text.into(),
        }
    }

    /// The entry without its text: two menus with the same layout differ only
    /// in texts, which an open menu can take in place.
    fn layout(&self) -> EntryLayout<'_> {
        match self {
            MenuEntry::Item { id, .. } => EntryLayout::Item(id),
            MenuEntry::Info { id, .. } => EntryLayout::Info(id),
            MenuEntry::Separator => EntryLayout::Separator,
        }
    }
}

fn push_common_footer(entries: &mut Vec<MenuEntry>, include_add_account: bool) {
    if !entries.is_empty() {
        entries.push(MenuEntry::Separator);
    }
    entries.push(MenuEntry::item("open-panel", "Open panel…"));
    if include_add_account {
        entries.push(MenuEntry::item("add-account", "Add account…"));
    }
    for (id, text) in [
        ("sessions", "Sessions…"),
        ("statistics", "Statistics…"),
        ("settings", "Settings…"),
    ] {
        entries.push(MenuEntry::item(id, text));
    }
    entries.push(MenuEntry::Separator);
    entries.push(MenuEntry::item("quit", "Quit seatswap"));
}

/// The right-click menu section for one provider in the unified tray menu.
fn provider_menu_section(
    provider: TrayProvider,
    multi: bool,
    snapshot: &Snapshot,
    now: DateTime<Utc>,
) -> Vec<MenuEntry> {
    let mut entries = Vec::new();
    match provider {
        TrayProvider::Claude => {
            if multi
                && (!snapshot.views.is_empty() || matches!(snapshot.live, LiveView::Unknown { .. }))
            {
                entries.push(MenuEntry::info("claude-header", "Claude"));
            }
            for view in &snapshot.views {
                entries.push(MenuEntry::item(
                    format!("account:{}", view.id),
                    menu_text(view, now),
                ));
            }
            if let LiveView::Unknown { email, org_name } = &snapshot.live {
                let who = email
                    .as_deref()
                    .or(org_name.as_deref())
                    .unwrap_or("new login");
                entries.push(MenuEntry::item(
                    "save-current",
                    format!("Save current login ({who})…"),
                ));
            }
            if let Some(usage) = active_view(&snapshot.views).and_then(|v| v.usage.as_ref()) {
                if let Some(summary) = format::account_limit_summary(usage, now) {
                    entries.push(MenuEntry::info("claude-summary", summary));
                }
                for (index, line) in format::extra_limit_lines(usage, now)
                    .into_iter()
                    .enumerate()
                {
                    entries.push(MenuEntry::info(format!("claude-limit:{index}"), line));
                }
            }
            if entries.is_empty() && multi {
                entries.push(MenuEntry::info("claude-status", "Claude — no live account"));
            }
        }
        TrayProvider::Codex => {
            let view = tray_provider(snapshot, TrayProvider::Codex);
            let abbr = view.map(|v| v.abbr.as_str()).unwrap_or("OA");
            let label = view.map(|v| v.label.as_str()).unwrap_or("OpenAI");
            let usage = view.and_then(|v| v.usage.as_ref()).or_else(|| {
                snapshot
                    .codex_logins
                    .iter()
                    .find(|login| login.live)
                    .and_then(|login| login.usage.as_ref())
            });
            if !snapshot.codex_logins.is_empty() {
                if multi {
                    entries.push(MenuEntry::info("codex-header", "Codex"));
                }
                for login in &snapshot.codex_logins {
                    entries.push(MenuEntry::item(
                        format!("codex:{}", login.account.acc),
                        codex_menu_text(login, now),
                    ));
                }
                if let Some(summary) = usage.and_then(|u| format::account_limit_summary(u, now)) {
                    entries.push(MenuEntry::info("codex-summary", summary));
                }
            } else {
                let status = if let Some(usage) = usage {
                    match format::account_limit_summary(usage, now) {
                        Some(summary) => format!("{abbr} · {label} — {summary}"),
                        None => format!("{abbr} · {label} — no usage yet"),
                    }
                } else if let Some(error) = view.and_then(|v| v.error.as_deref()) {
                    format!("{abbr} · {label} — {error}")
                } else {
                    format!("{abbr} · {label} — no usage yet")
                };
                entries.push(MenuEntry::info("codex-status", status));
            }
            if let Some(usage) = usage {
                for (index, line) in format::extra_limit_lines(usage, now)
                    .into_iter()
                    .enumerate()
                {
                    entries.push(MenuEntry::info(format!("codex-limit:{index}"), line));
                }
            }
        }
        TrayProvider::Google => {
            let view = tray_provider(snapshot, TrayProvider::Google);
            let abbr = view.map(|v| v.abbr.as_str()).unwrap_or("GO");
            let label = view.map(|v| v.label.as_str()).unwrap_or("Google");
            let lines = view
                .and_then(|v| v.usage.as_ref())
                .map(|usage| format::google_limit_lines(usage, now))
                .unwrap_or_default();
            if !lines.is_empty() {
                entries.push(MenuEntry::info(
                    "google-header",
                    format!("{abbr} · {label}"),
                ));
                for (index, line) in lines.into_iter().enumerate() {
                    entries.push(MenuEntry::info(format!("google-limit:{index}"), line));
                }
            } else if let Some(error) = view.and_then(|v| v.error.as_deref()) {
                entries.push(MenuEntry::info(
                    "google-status",
                    format!("{abbr} · {label} — {error}"),
                ));
            } else if view.is_some_and(|v| v.can_connect) {
                entries.push(MenuEntry::info(
                    "google-status",
                    format!("{abbr} · {label} — agy not connected"),
                ));
            } else {
                entries.push(MenuEntry::info(
                    "google-status",
                    format!("{abbr} · {label} — no usage yet"),
                ));
            }
            if view.is_some_and(|v| v.can_connect) {
                entries.push(MenuEntry::item("connect-agy", "Connect agy…"));
            }
        }
        TrayProvider::Ollama => {
            let view = tray_provider(snapshot, TrayProvider::Ollama);
            let abbr = view.map(|v| v.abbr.as_str()).unwrap_or("OL");
            let label = view.map(|v| v.label.as_str()).unwrap_or("Ollama");
            let line = format::ollama_tray_tooltip(
                abbr,
                label,
                view.and_then(|v| v.usage.as_ref()),
                view.and_then(|v| v.credits.as_ref()),
                view.is_some_and(|v| v.not_running),
                view.and_then(|v| v.error.as_deref()),
                now,
            );
            entries.push(MenuEntry::info("ollama-status", line));
        }
    }
    entries
}

/// The unified right-click menu entries for all visible gauges in configured
/// left-to-right order, followed by the shared footer.
pub(crate) fn combined_menu_entries(
    gauges: &[TrayGaugeConfig],
    snapshot: &Snapshot,
    now: DateTime<Utc>,
) -> Vec<MenuEntry> {
    let mut entries = Vec::new();
    let multi = gauges.len() > 1;
    for gauge in gauges {
        let section = provider_menu_section(gauge.provider, multi, snapshot, now);
        if section.is_empty() {
            continue;
        }
        if !entries.is_empty() {
            entries.push(MenuEntry::Separator);
        }
        entries.extend(section);
    }
    let include_add_account =
        gauges.iter().any(|g| g.provider == TrayProvider::Claude) || claude_found(snapshot);
    push_common_footer(&mut entries, include_add_account);
    entries
}

#[cfg(test)]
fn provider_menu_entries(
    provider: TrayProvider,
    snapshot: &Snapshot,
    now: DateTime<Utc>,
) -> Vec<MenuEntry> {
    let gauge = TrayGaugeConfig {
        provider,
        enabled: true,
        color: TrayColorMode::Provider,
    };
    combined_menu_entries(&[gauge], snapshot, now)
}

fn build_menu(app: &AppHandle, entries: &[MenuEntry]) -> tauri::Result<Menu<tauri::Wry>> {
    let menu = Menu::new(app)?;
    for entry in entries {
        match entry {
            MenuEntry::Item { id, text } => {
                let item = MenuItem::with_id(app, id.as_str(), text, true, None::<&str>)?;
                menu.append(&item)?;
            }
            MenuEntry::Info { id, text } => {
                let item = MenuItem::with_id(app, id.as_str(), text, false, None::<&str>)?;
                menu.append(&item)?;
            }
            MenuEntry::Separator => menu.append(&PredefinedMenuItem::separator(app)?)?,
        }
    }
    Ok(menu)
}

/// The menu one tray slot shows now, with the entries it was built from.
struct AppliedMenu {
    entries: Vec<MenuEntry>,
    menu: Menu<tauri::Wry>,
}

/// What a new list of entries needs from the menu a tray slot shows.
#[derive(Debug, PartialEq, Eq)]
enum MenuChange {
    /// The same entries: nothing to do.
    None,
    /// The same items in the same order; these items' texts changed.
    Texts(Vec<(String, String)>),
    /// Items came, went or moved: a new menu.
    Rebuild,
}

fn menu_change(applied: Option<&[MenuEntry]>, entries: &[MenuEntry]) -> MenuChange {
    let Some(applied) = applied else {
        return MenuChange::Rebuild;
    };
    if applied == entries {
        return MenuChange::None;
    }
    let same_layout = applied.len() == entries.len()
        && applied
            .iter()
            .zip(entries)
            .all(|(old, new)| old.layout() == new.layout());
    if !same_layout {
        return MenuChange::Rebuild;
    }
    MenuChange::Texts(
        applied
            .iter()
            .zip(entries)
            .filter_map(|(old, new)| match (old, new) {
                (MenuEntry::Item { text: old, .. }, MenuEntry::Item { id, text })
                | (MenuEntry::Info { text: old, .. }, MenuEntry::Info { id, text })
                    if old != text =>
                {
                    Some((id.clone(), text.clone()))
                }
                _ => None,
            })
            .collect(),
    )
}

/// Show `entries` in one tray slot's menu. Replacing the menu closes it while
/// it is open on Windows, and a snapshot comes with every sessions pass (about
/// once a second while a session works), so the menu is replaced only when its
/// items change; a changed text is set on the item in place, which an open
/// menu keeps.
fn apply_menu(
    tray: &TrayIcon,
    applied: &mut AppliedMenu,
    entries: Vec<MenuEntry>,
) -> Result<(), String> {
    match menu_change(Some(applied.entries.as_slice()), &entries) {
        MenuChange::None => Ok(()),
        MenuChange::Texts(texts) => {
            for (id, text) in &texts {
                let Some(item) = applied.menu.get(id.as_str()) else {
                    return Err(format!("the tray menu has no item {id}"));
                };
                let Some(item) = item.as_menuitem() else {
                    return Err(format!("the tray menu's {id} is not a plain item"));
                };
                item.set_text(text).map_err(|error| error.to_string())?;
            }
            applied.entries = entries;
            Ok(())
        }
        MenuChange::Rebuild => {
            let menu =
                build_menu(tray.app_handle(), &entries).map_err(|error| error.to_string())?;
            tray.set_menu(Some(menu.clone()))
                .map_err(|error| error.to_string())?;
            *applied = AppliedMenu { entries, menu };
            Ok(())
        }
    }
}

fn menu_event(app: &AppHandle, id: &str) {
    match id {
        "open-panel" => super::show_panel(app, "main"),
        "add-account" | "save-current" => super::show_panel(app, "add"),
        "sessions" => super::show_window(app, "sessions"),
        "statistics" => super::show_window(app, "statistics"),
        "settings" => super::show_window(app, "settings"),
        "connect-agy" => super::request_connect_agy(app),
        "quit" => app.exit(0),
        other => {
            if let Some(key) = other.strip_prefix("account:") {
                super::request_switch(
                    app,
                    key.to_string(),
                    seatswap_core::switcher::UnsavedPolicy::Refuse,
                    None,
                );
            } else if let Some(acc) = other.strip_prefix("codex:") {
                super::request_switch_codex(app, acc.to_string());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use seatswap_core::api::{Limit, LimitKind, Severity};
    use seatswap_core::store::Settings;

    use chrono::Duration;

    const ACCOUNT: &str = "account:5f0c2a7e-3b1d-4c8e-9a6f-2d7b8e1c4f30";

    fn entries(account_text: &str, save_current: bool) -> Vec<MenuEntry> {
        let mut entries = vec![MenuEntry::item(ACCOUNT, account_text)];
        if save_current {
            entries.push(MenuEntry::item("save-current", "Save current login (sam)…"));
        }
        entries.push(MenuEntry::Separator);
        entries.push(MenuEntry::item("quit", "Quit seatswap"));
        entries
    }

    #[test]
    fn the_same_menu_is_left_alone() {
        let menu = entries("LB · 41 % · resets in 2h", false);
        assert_eq!(menu_change(Some(&menu), &menu), MenuChange::None);
    }

    #[test]
    fn a_changed_text_is_set_in_place() {
        let old = entries("LB · 41 % · resets in 2h", false);
        let new = entries("LB · 42 % · resets in 2h", false);
        assert_eq!(
            menu_change(Some(&old), &new),
            MenuChange::Texts(vec![(
                ACCOUNT.to_string(),
                "LB · 42 % · resets in 2h".to_string()
            )])
        );
    }

    #[test]
    fn a_new_item_or_no_menu_yet_builds_the_menu_again() {
        let old = entries("LB · 41 %", false);
        let new = entries("LB · 41 %", true);
        assert_eq!(menu_change(Some(&old), &new), MenuChange::Rebuild);
        assert_eq!(menu_change(Some(&new), &old), MenuChange::Rebuild);
        assert_eq!(menu_change(None, &new), MenuChange::Rebuild);
    }

    fn usage(limits: Vec<Limit>) -> Usage {
        Usage {
            limits,
            extra_usage_enabled: false,
            warnings: Vec::new(),
        }
    }

    fn limit(
        kind: LimitKind,
        percent: f64,
        active: bool,
        resets_at: Option<DateTime<Utc>>,
    ) -> Limit {
        Limit {
            kind,
            percent,
            severity: Severity::Normal,
            resets_at,
            model: None,
            is_active: active,
        }
    }

    fn view(
        abbr: &str,
        label: &str,
        is_active: bool,
        usage: Option<Usage>,
        login_state: LoginState,
    ) -> AccountView {
        AccountView {
            id: format!("id-{abbr}"),
            label: label.to_string(),
            abbr: abbr.to_string(),
            color: "#1e3a8a".to_string(),
            email: Some("someone@example.com".to_string()),
            plan: None,
            auto_burn: true,
            is_active,
            login_state,
            login_ends_at_ms: None,
            login_days_left: None,
            usage,
            usable: true,
            blocked_until: None,
            blocker: None,
            fetched_at: None,
            last_error: None,
        }
    }

    fn both_limits() -> Usage {
        let now = Utc::now();
        usage(vec![
            limit(
                LimitKind::Session,
                97.0,
                true,
                Some(now + Duration::minutes(72)),
            ),
            limit(
                LimitKind::WeeklyAll,
                48.0,
                false,
                Some(now + Duration::hours(72)),
            ),
        ])
    }

    fn weekly_only() -> Usage {
        usage(vec![limit(
            LimitKind::WeeklyAll,
            31.0,
            true,
            Some(Utc::now() + Duration::hours(72)),
        )])
    }

    #[test]
    fn icon_limit_chooses_binding_session_or_week() {
        let mut settings = Settings::default();
        let views = vec![view(
            "AC",
            "Acme",
            true,
            Some(both_limits()),
            LoginState::Ok,
        )];

        settings.icon_limit = IconLimit::Binding;
        let spec = icon_spec(&views, Some(&settings));
        // Both limits exist with 5h (97%) > week (48%): base arc is week,
        // extension arc is 5h in its critical red load colour.
        assert_eq!(spec.ring, Some((48.0, [0x22, 0xc5, 0x5e])));
        assert_eq!(spec.ring_extension, Some((97.0, [0xef, 0x44, 0x44])));

        settings.icon_limit = IconLimit::Session;
        let spec = icon_spec(&views, Some(&settings));
        assert_eq!(spec.ring.map(|(percent, _)| percent), Some(97.0));
        assert_eq!(spec.ring_extension, None);

        settings.icon_limit = IconLimit::Week;
        let spec = icon_spec(&views, Some(&settings));
        assert_eq!(spec.ring.map(|(percent, _)| percent), Some(48.0));
        assert_eq!(spec.ring_extension, None);
    }

    #[test]
    fn binding_5h_above_week_splits_ring_and_tints_same_band_or_zero_week() {
        let settings = Settings {
            icon_limit: IconLimit::Binding,
            icon_text: IconText::Percent,
            ..Settings::default()
        };
        let make_views = |week_pct: f64, sess_pct: f64| {
            vec![view(
                "AC",
                "Acme",
                true,
                Some(usage(vec![
                    limit(LimitKind::Session, sess_pct, sess_pct >= week_pct, None),
                    limit(LimitKind::WeeklyAll, week_pct, week_pct > sess_pct, None),
                ])),
                LoginState::Ok,
            )]
        };

        // 1. Same-band Fine (week 28%, session 64%) -> green base, mint tint extension.
        let spec = icon_spec(&make_views(28.0, 64.0), Some(&settings));
        assert_eq!(spec.ring, Some((28.0, [0x22, 0xc5, 0x5e])));
        assert_eq!(spec.ring_extension, Some((64.0, [0x86, 0xef, 0xac])));
        assert_eq!(spec.text, "64");
        assert!(!spec.locked);

        // 2. Cross-band (week 42%, session 82%) -> green base, solid amber extension.
        let spec = icon_spec(&make_views(42.0, 82.0), Some(&settings));
        assert_eq!(spec.ring, Some((42.0, [0x22, 0xc5, 0x5e])));
        assert_eq!(spec.ring_extension, Some((82.0, [0xf5, 0x9e, 0x0b])));
        assert_eq!(spec.text, "82");
        assert!(!spec.locked);

        // 3. Same-band Close (week 72%, session 88%) -> amber base, gold tint extension.
        let spec = icon_spec(&make_views(72.0, 88.0), Some(&settings));
        assert_eq!(spec.ring, Some((72.0, [0xf5, 0x9e, 0x0b])));
        assert_eq!(spec.ring_extension, Some((88.0, [0xfd, 0xe0, 0x47])));
        assert_eq!(spec.text, "88");
        assert!(!spec.locked);

        // 4. Same-colour Critical + Locked (week 92%, session 100%) -> red base, rose tint, locked.
        let spec = icon_spec(&make_views(92.0, 100.0), Some(&settings));
        assert_eq!(spec.ring, Some((92.0, [0xef, 0x44, 0x44])));
        assert_eq!(spec.ring_extension, Some((100.0, [0xfc, 0xa5, 0xa5])));
        assert!(spec.locked);
        assert_eq!(spec.text, "99");

        // 5. Zero / near-zero week (week 0%, session 80%) -> tinted gold extension (not solid amber).
        let spec = icon_spec(&make_views(0.0, 80.0), Some(&settings));
        assert_eq!(spec.ring, Some((0.0, [0x22, 0xc5, 0x5e])));
        assert_eq!(spec.ring_extension, Some((80.0, [0xfd, 0xe0, 0x47])));
        assert_eq!(spec.text, "80");

        let spec = icon_spec(&make_views(1.5, 80.0), Some(&settings));
        assert_eq!(spec.ring, Some((1.5, [0x22, 0xc5, 0x5e])));
        assert_eq!(spec.ring_extension, Some((80.0, [0xfd, 0xe0, 0x47])));

        // Exact 2.0% threshold uses the solid cross-band colour.
        let spec = icon_spec(&make_views(2.0, 80.0), Some(&settings));
        assert_eq!(spec.ring, Some((2.0, [0x22, 0xc5, 0x5e])));
        assert_eq!(spec.ring_extension, Some((80.0, [0xf5, 0x9e, 0x0b])));

        // 6. Week binding or equal -> single ring, no extension.
        let spec = icon_spec(&make_views(82.0, 30.0), Some(&settings));
        assert_eq!(spec.ring, Some((82.0, [0xf5, 0x9e, 0x0b])));
        assert_eq!(spec.ring_extension, None);
        assert_eq!(spec.text, "82");

        let spec = icon_spec(&make_views(50.0, 50.0), Some(&settings));
        assert_eq!(spec.ring, Some((50.0, [0x22, 0xc5, 0x5e])));
        assert_eq!(spec.ring_extension, None);
        assert_eq!(spec.text, "50");

        // Session only (no weekly limit) -> single ring, no extension.
        let session_only = vec![view(
            "AC",
            "Acme",
            true,
            Some(usage(vec![limit(LimitKind::Session, 64.0, true, None)])),
            LoginState::Ok,
        )];
        let spec = icon_spec(&session_only, Some(&settings));
        assert_eq!(spec.ring, Some((64.0, [0x22, 0xc5, 0x5e])));
        assert_eq!(spec.ring_extension, None);
    }

    #[test]
    fn icon_text_percent_shows_the_rings_limit_with_100_as_99() {
        let mut settings = Settings::default();
        let views = vec![view(
            "AC",
            "Acme",
            true,
            Some(both_limits()),
            LoginState::Ok,
        )];
        assert_eq!(icon_spec(&views, Some(&settings)).text, "AC");

        settings.icon_text = IconText::Percent;
        assert_eq!(icon_spec(&views, Some(&settings)).text, "97");
        settings.icon_limit = IconLimit::Week;
        assert_eq!(icon_spec(&views, Some(&settings)).text, "48");

        settings.icon_limit = IconLimit::Session;
        for (percent, shown) in [
            (100.0, "99"),
            (99.6, "99"),
            (99.4, "99"),
            (7.2, "7"),
            (0.0, "0"),
        ] {
            let full = vec![view(
                "AC",
                "Acme",
                true,
                Some(usage(vec![limit(LimitKind::Session, percent, true, None)])),
                LoginState::Ok,
            )];
            assert_eq!(icon_spec(&full, Some(&settings)).text, shown, "{percent} %");
        }
    }

    #[test]
    fn icon_text_percent_without_a_reading_shows_the_letters() {
        let settings = Settings {
            icon_text: IconText::Percent,
            ..Settings::default()
        };
        let views = vec![view("AC", "Acme", true, None, LoginState::Ok)];
        let spec = icon_spec(&views, Some(&settings));
        assert_eq!(spec.text, "AC");
        assert_eq!(spec.ring, None);
    }

    #[test]
    fn a_full_limit_is_locked() {
        let settings = Settings {
            icon_limit: IconLimit::Session,
            ..Settings::default()
        };
        let views = vec![view(
            "AC",
            "Acme",
            true,
            Some(usage(vec![limit(LimitKind::Session, 100.0, true, None)])),
            LoginState::Ok,
        )];
        let spec = icon_spec(&views, Some(&settings));
        assert!(spec.locked);
        assert_eq!(spec.text, "AC");
        assert_eq!(spec.account_color, [0x1e, 0x3a, 0x8a]);
    }

    #[test]
    fn no_usage_gives_a_grey_ring_and_no_live_account_gets_the_unknown_icon() {
        let settings = Settings::default();
        let views = vec![view("AC", "Acme", true, None, LoginState::Ok)];
        assert_eq!(icon_spec(&views, Some(&settings)).ring, None);

        let spec = icon_spec(&[], Some(&settings));
        assert_eq!(spec.text, "?");
        assert_eq!(spec.account_color, GREY);
        assert_eq!(spec.ring, None);
        assert!(!spec.locked);
    }

    #[test]
    fn tray_text_follows_the_setting() {
        let now = Utc::now();
        let views = vec![view(
            "AC",
            "Acme",
            true,
            Some(both_limits()),
            LoginState::Ok,
        )];

        let settings = Settings::default();
        assert_eq!(tray_text(&views, Some(&settings), now), "97%");

        let settings = Settings {
            tray_text: TrayText::PercentReset,
            ..Settings::default()
        };
        assert!(tray_text(&views, Some(&settings), now).starts_with("97% · "));

        let settings = Settings {
            tray_text: TrayText::Off,
            ..Settings::default()
        };
        assert_eq!(tray_text(&views, Some(&settings), now), "");
        assert_eq!(tray_text(&[], Some(&settings), now), "");
    }

    #[test]
    fn menu_texts_show_the_binding_limit_and_the_live_mark() {
        let now = Utc::now();
        let with_both = view("AC", "Acme", true, Some(both_limits()), LoginState::Ok);
        let text = menu_text(&with_both, now);
        assert!(text.starts_with("AC  Acme   97 % · "), "{text}");
        assert!(text.ends_with("✓"), "{text}");

        let weekly = view("P", "Private", false, Some(weekly_only()), LoginState::Ok);
        let text = menu_text(&weekly, now);
        assert!(text.starts_with("P  Private   31 % · "), "{text}");
        assert!(!text.ends_with("✓"), "{text}");

        let logged_out = view("AC", "Acme", false, None, LoginState::LoggedOut);
        let text = menu_text(&logged_out, now);
        assert!(text.contains("logged out"), "{text}");
    }

    #[test]
    fn fit_tooltip_keeps_a_text_that_fits() {
        assert_eq!(fit_tooltip("AS · Acme — 42 %", 127), "AS · Acme — 42 %");
        let exact = "a".repeat(127);
        assert_eq!(fit_tooltip(&exact, 127), exact);
    }

    #[test]
    fn fit_tooltip_cuts_one_unit_over_and_marks_it() {
        let text = format!("{}b", "a".repeat(127));
        let fitted = fit_tooltip(&text, 127);
        assert_eq!(fitted, format!("{}…", "a".repeat(126)));
        assert_eq!(fitted.encode_utf16().count(), 127);
    }

    #[test]
    fn fit_tooltip_never_splits_a_two_unit_character() {
        // 125 units, then an emoji of two units across the cut point at 126.
        let text = format!("{}🔥 and more", "a".repeat(125));
        let fitted = fit_tooltip(&text, 127);
        assert_eq!(fitted, format!("{}…", "a".repeat(125)));
        assert!(fitted.encode_utf16().count() <= 127);
    }

    #[test]
    fn tooltips_follow_the_live_account_shape() {
        let now = Utc::now();
        let views = vec![view(
            "AC",
            "Acme",
            true,
            Some(both_limits()),
            LoginState::Ok,
        )];
        let snapshot = snapshot_with(views, None);
        let text = tooltip(&snapshot, now);
        assert!(text.starts_with("AC · Acme — session 97 %"), "{text}");
        assert!(text.contains("week 48 %"), "{text}");

        let views = vec![view(
            "P",
            "Private",
            true,
            Some(weekly_only()),
            LoginState::Ok,
        )];
        let text = tooltip(&snapshot_with(views, None), now);
        assert!(text.starts_with("P · Private — week 31 %"), "{text}");

        let text = tooltip(&snapshot_with(Vec::new(), None), now);
        assert_eq!(text, "seatswap — no live account");

        let text = tooltip(&snapshot_with(Vec::new(), Some("accounts.json: nope")), now);
        assert!(text.contains("accounts.json: nope"), "{text}");
    }

    #[test]
    fn single_model_limits_do_not_affect_tray_icon_text_menu_or_tooltip() {
        let now = Utc::now();
        let scoped_active = usage(vec![
            limit(
                LimitKind::Session,
                15.0,
                false,
                Some(now + Duration::minutes(72)),
            ),
            limit(
                LimitKind::WeeklyAll,
                82.0,
                false,
                Some(now + Duration::hours(72)),
            ),
            Limit {
                kind: LimitKind::WeeklyScoped,
                percent: 94.0,
                severity: Severity::Critical,
                resets_at: Some(now + Duration::hours(72)),
                model: Some("Fable".to_string()),
                is_active: true,
            },
        ]);
        let views = vec![view(
            "AC",
            "Acme",
            true,
            Some(scoped_active),
            LoginState::Ok,
        )];
        let settings = Settings {
            icon_limit: IconLimit::Binding,
            icon_text: IconText::Percent,
            tray_text: TrayText::Percent,
            ..Settings::default()
        };

        let spec = icon_spec(&views, Some(&settings));
        assert_eq!(spec.text, "82");
        assert_eq!(spec.ring.map(|(percent, _)| percent), Some(82.0));
        assert_eq!(spec.ring_extension, None);

        let text = tray_text(&views, Some(&settings), now);
        assert_eq!(text, "82%");
        assert!(!text.contains("94"), "{text}");

        let menu = menu_text(&views[0], now);
        assert!(menu.starts_with("AC  Acme   82 % · "), "{menu}");
        assert!(!menu.contains("94"), "{menu}");

        let tip = tooltip(&snapshot_with(views, None), now);
        let first_line = tip.lines().next().unwrap_or("");
        assert!(first_line.starts_with("AC · Acme — session 15 %"), "{tip}");
        assert!(first_line.contains("week 82 %"), "{tip}");
        assert!(!first_line.contains("94"), "{tip}");
        assert!(tip.contains("\nFable week 94 %"), "{tip}");
    }

    fn snapshot_with(views: Vec<AccountView>, error: Option<&str>) -> Snapshot {
        Snapshot {
            accounts: Vec::new(),
            provider_subscriptions: Vec::new(),
            codex_logins: Vec::new(),
            tray_providers: Vec::new(),
            active_id: views
                .iter()
                .find(|view| view.is_active)
                .map(|view| view.id.clone()),
            views,
            live: LiveView::NoLogin,
            burn: None,
            warnings: Vec::new(),
            pending: None,
            secrets_warning: None,
            last_poll_at: None,
            error: error.map(str::to_string),
            sessions: None,
            providers: Vec::new(),
            settings: Some(Settings::default()),
            claude_config_dir: String::new(),
            claude_not_set_up: false,
        }
    }

    fn tray_provider_view(
        provider: seatswap_core::store::TrayProvider,
        found: bool,
        abbr: &str,
        label: &str,
        account_color: Option<&str>,
        usage: Option<Usage>,
    ) -> super::super::providers_rt::TrayProviderView {
        super::super::providers_rt::TrayProviderView {
            provider,
            found,
            abbr: abbr.to_string(),
            label: label.to_string(),
            account_color: account_color.map(str::to_string),
            usage,
            credits: None,
            not_running: false,
            can_connect: false,
            error: None,
        }
    }

    #[test]
    fn desired_tray_gauges_filters_to_enabled_and_found_in_configured_order() {
        use seatswap_core::store::{TrayColorMode, TrayGaugeConfig, TrayProvider};

        let mut snapshot = snapshot_with(
            vec![view("PR", "Private", true, None, LoginState::Ok)],
            None,
        );
        snapshot.tray_providers = vec![
            tray_provider_view(TrayProvider::Google, true, "GO", "Google", None, None),
            tray_provider_view(TrayProvider::Codex, false, "OA", "OpenAI", None, None),
            tray_provider_view(TrayProvider::Ollama, true, "OL", "Ollama", None, None),
        ];
        let settings = Settings {
            tray_gauges: vec![
                TrayGaugeConfig {
                    provider: TrayProvider::Ollama,
                    enabled: true,
                    color: TrayColorMode::Provider,
                },
                TrayGaugeConfig {
                    provider: TrayProvider::Google,
                    enabled: false,
                    color: TrayColorMode::Provider,
                },
                TrayGaugeConfig {
                    provider: TrayProvider::Codex,
                    enabled: true,
                    color: TrayColorMode::Provider,
                },
                TrayGaugeConfig {
                    provider: TrayProvider::Claude,
                    enabled: true,
                    color: TrayColorMode::Account,
                },
            ],
            ..Settings::default()
        };
        snapshot.settings = Some(settings);

        let desired = desired_gauges(&snapshot);
        let providers: Vec<TrayProvider> = desired.iter().map(|g| g.provider).collect();
        assert_eq!(providers, vec![TrayProvider::Ollama, TrayProvider::Claude]);

        // Claude not set up with no views and NoLogin -> not found.
        let mut no_claude = snapshot_with(Vec::new(), None);
        no_claude.claude_not_set_up = true;
        assert!(!claude_found(&no_claude));
        assert!(desired_gauges(&no_claude).is_empty());

        // Fallback gauge when settings is None or error is Some and no gauges match.
        no_claude.error = Some("watcher failed".to_string());
        let fallback = desired_gauges(&no_claude);
        assert_eq!(fallback.len(), 1);
        assert_eq!(fallback[0].provider, TrayProvider::Claude);

        let mut no_settings = snapshot_with(Vec::new(), None);
        no_settings.settings = None;
        let fallback = desired_gauges(&no_settings);
        assert_eq!(fallback.len(), 1);
        assert_eq!(fallback[0].provider, TrayProvider::Claude);
    }

    #[test]
    fn per_provider_disc_color_switches_independently_between_brand_and_account() {
        use seatswap_core::store::{TrayColorMode, TrayGaugeConfig, TrayProvider};

        let mut snapshot = snapshot_with(
            vec![view("PR", "Private", true, None, LoginState::Ok)],
            None,
        );
        snapshot.tray_providers = vec![
            tray_provider_view(
                TrayProvider::Google,
                true,
                "GO",
                "Google",
                Some("#10b981"),
                None,
            ),
            tray_provider_view(
                TrayProvider::Codex,
                true,
                "OA",
                "OpenAI",
                Some("#8b5cf6"),
                None,
            ),
            tray_provider_view(TrayProvider::Ollama, true, "OL", "Ollama", None, None),
        ];

        // Brand colors for all four providers.
        let claude_brand = provider_icon_spec(
            &TrayGaugeConfig {
                provider: TrayProvider::Claude,
                enabled: true,
                color: TrayColorMode::Provider,
            },
            &snapshot,
        );
        assert_eq!(claude_brand.account_color, [0xd9, 0x77, 0x57]);

        let google_brand = provider_icon_spec(
            &TrayGaugeConfig {
                provider: TrayProvider::Google,
                enabled: true,
                color: TrayColorMode::Provider,
            },
            &snapshot,
        );
        assert_eq!(google_brand.account_color, [0x25, 0x63, 0xeb]);

        let codex_brand = provider_icon_spec(
            &TrayGaugeConfig {
                provider: TrayProvider::Codex,
                enabled: true,
                color: TrayColorMode::Provider,
            },
            &snapshot,
        );
        assert_eq!(codex_brand.account_color, [0x11, 0x13, 0x18]);

        let ollama_brand = provider_icon_spec(
            &TrayGaugeConfig {
                provider: TrayProvider::Ollama,
                enabled: true,
                color: TrayColorMode::Provider,
            },
            &snapshot,
        );
        assert_eq!(ollama_brand.account_color, [0xf8, 0xfa, 0xfc]);

        // Switching individual providers to Account uses their account/subscription colour,
        // falling back to GREY when no account colour exists.
        let claude_acct = provider_icon_spec(
            &TrayGaugeConfig {
                provider: TrayProvider::Claude,
                enabled: true,
                color: TrayColorMode::Account,
            },
            &snapshot,
        );
        assert_eq!(claude_acct.account_color, [0x1e, 0x3a, 0x8a]);

        let google_acct = provider_icon_spec(
            &TrayGaugeConfig {
                provider: TrayProvider::Google,
                enabled: true,
                color: TrayColorMode::Account,
            },
            &snapshot,
        );
        assert_eq!(google_acct.account_color, [0x10, 0xb9, 0x81]);

        let codex_acct = provider_icon_spec(
            &TrayGaugeConfig {
                provider: TrayProvider::Codex,
                enabled: true,
                color: TrayColorMode::Account,
            },
            &snapshot,
        );
        assert_eq!(codex_acct.account_color, [0x8b, 0x5c, 0xf6]);

        let ollama_acct_missing = provider_icon_spec(
            &TrayGaugeConfig {
                provider: TrayProvider::Ollama,
                enabled: true,
                color: TrayColorMode::Account,
            },
            &snapshot,
        );
        assert_eq!(ollama_acct_missing.account_color, GREY);
    }

    #[test]
    fn google_and_ollama_tray_icons_render_gemini_split_ring_and_monthly_or_offline_states() {
        use seatswap_core::store::{TrayColorMode, TrayGaugeConfig, TrayProvider};

        let google_usage = usage(vec![
            Limit {
                kind: LimitKind::WeeklyScoped,
                percent: 40.0,
                severity: Severity::Normal,
                resets_at: None,
                model: Some("Gemini".to_string()),
                is_active: false,
            },
            Limit {
                kind: LimitKind::Session,
                percent: 82.0,
                severity: Severity::Normal,
                resets_at: None,
                model: Some("Gemini".to_string()),
                is_active: false,
            },
            Limit {
                kind: LimitKind::WeeklyScoped,
                percent: 95.0,
                severity: Severity::Critical,
                resets_at: None,
                model: Some("Claude/GPT".to_string()),
                is_active: true,
            },
        ]);
        let ollama_monthly = usage(vec![Limit {
            kind: LimitKind::Other("monthly_credits".to_string()),
            percent: 29.0,
            severity: Severity::Normal,
            resets_at: None,
            model: None,
            is_active: true,
        }]);

        let mut snapshot = snapshot_with(Vec::new(), None);
        snapshot.settings = Some(Settings {
            icon_limit: IconLimit::Binding,
            icon_text: IconText::Percent,
            ..Settings::default()
        });
        snapshot.tray_providers = vec![
            tray_provider_view(
                TrayProvider::Google,
                true,
                "GO",
                "Google",
                None,
                Some(google_usage),
            ),
            tray_provider_view(
                TrayProvider::Ollama,
                true,
                "OL",
                "Ollama",
                None,
                Some(ollama_monthly),
            ),
        ];

        let google_cfg = TrayGaugeConfig {
            provider: TrayProvider::Google,
            enabled: true,
            color: TrayColorMode::Provider,
        };
        let spec = provider_icon_spec(&google_cfg, &snapshot);
        assert_eq!(spec.ring, Some((40.0, [0x22, 0xc5, 0x5e])));
        assert_eq!(spec.ring_extension, Some((82.0, [0xf5, 0x9e, 0x0b])));
        assert_eq!(spec.text, "82");
        assert!(!spec.locked);

        // Week-only setting selects Gemini week (40%) without extension.
        snapshot.settings.as_mut().expect("settings").icon_limit = IconLimit::Week;
        let week_spec = provider_icon_spec(&google_cfg, &snapshot);
        assert_eq!(week_spec.ring, Some((40.0, [0x22, 0xc5, 0x5e])));
        assert_eq!(week_spec.ring_extension, None);
        assert_eq!(week_spec.text, "40");

        // Ollama monthly credits: single ring arc, percent text.
        let ollama_cfg = TrayGaugeConfig {
            provider: TrayProvider::Ollama,
            enabled: true,
            color: TrayColorMode::Provider,
        };
        let ollama_spec = provider_icon_spec(&ollama_cfg, &snapshot);
        assert_eq!(ollama_spec.ring, Some((29.0, [0x22, 0xc5, 0x5e])));
        assert_eq!(ollama_spec.ring_extension, None);
        assert_eq!(ollama_spec.text, "29");
        assert!(!ollama_spec.locked);

        // Ollama offline: grey ring (None) and abbr letters even when iconText is Percent.
        snapshot.tray_providers[1].not_running = true;
        let offline_spec = provider_icon_spec(&ollama_cfg, &snapshot);
        assert_eq!(offline_spec.ring, None);
        assert_eq!(offline_spec.ring_extension, None);
        assert_eq!(offline_spec.text, "OL");
        assert!(!offline_spec.locked);
    }

    #[test]
    fn provider_tooltips_and_menus_include_weekly_and_model_resets_and_codex_logins() {
        use super::super::providers_rt::{CodexLoginState, CodexLoginView};
        use seatswap_core::history::AccountRef;
        use seatswap_core::providers::{Credits, CODEX_ORG};
        use seatswap_core::store::TrayProvider;

        let now: DateTime<Utc> = "2026-11-10T12:00:00Z".parse().expect("now");
        let sess_reset = now + Duration::minutes(90);
        let week_reset = now + Duration::hours(72);

        let claude_usage = usage(vec![
            limit(LimitKind::Session, 35.0, false, Some(sess_reset)),
            limit(LimitKind::WeeklyAll, 62.0, true, Some(week_reset)),
            Limit {
                kind: LimitKind::WeeklyScoped,
                percent: 88.0,
                severity: Severity::Normal,
                resets_at: Some(week_reset),
                model: Some("Sonnet".to_string()),
                is_active: false,
            },
        ]);
        let codex_usage = usage(vec![
            limit(LimitKind::Session, 12.0, false, Some(sess_reset)),
            limit(LimitKind::WeeklyAll, 48.0, true, Some(week_reset)),
            Limit {
                kind: LimitKind::WeeklyScoped,
                percent: 25.0,
                severity: Severity::Normal,
                resets_at: Some(week_reset),
                model: Some("GPT-5.3-Codex-Spark".to_string()),
                is_active: false,
            },
        ]);
        let google_usage = usage(vec![
            Limit {
                kind: LimitKind::Session,
                percent: 50.0,
                severity: Severity::Normal,
                resets_at: Some(sess_reset),
                model: Some("Gemini".to_string()),
                is_active: false,
            },
            Limit {
                kind: LimitKind::WeeklyScoped,
                percent: 20.0,
                severity: Severity::Normal,
                resets_at: Some(week_reset),
                model: Some("Gemini".to_string()),
                is_active: false,
            },
            Limit {
                kind: LimitKind::Session,
                percent: 10.0,
                severity: Severity::Normal,
                resets_at: Some(sess_reset),
                model: Some("Claude/GPT".to_string()),
                is_active: false,
            },
            Limit {
                kind: LimitKind::WeeklyScoped,
                percent: 40.0,
                severity: Severity::Normal,
                resets_at: Some(week_reset),
                model: Some("Claude/GPT".to_string()),
                is_active: false,
            },
        ]);
        let ollama_usage = usage(vec![Limit {
            kind: LimitKind::Other("monthly_credits".to_string()),
            percent: 29.2,
            severity: Severity::Normal,
            resets_at: Some("2026-12-03T00:00:00Z".parse().expect("until")),
            model: None,
            is_active: true,
        }]);

        let mut snapshot = snapshot_with(
            vec![view(
                "PR",
                "Private",
                true,
                Some(claude_usage),
                LoginState::Ok,
            )],
            None,
        );
        snapshot.codex_logins = vec![
            CodexLoginView {
                account: AccountRef {
                    acc: "0f3a6c2e-7b1d-4e9a-8c5f-2d4b6a8e0c13".to_string(),
                    org: CODEX_ORG.to_string(),
                },
                abbr: "OA".to_string(),
                label: "OpenAI".to_string(),
                color: "#10b981".to_string(),
                plan: Some("Plus".to_string()),
                live: true,
                usage: Some(codex_usage.clone()),
                fetched_at: None,
                state: CodexLoginState::Ok,
                message: None,
                remove_note: None,
            },
            CodexLoginView {
                account: AccountRef {
                    acc: "7d2b9e4c-1a3f-4c5e-8b6d-9f0a1c2e3d4b".to_string(),
                    org: CODEX_ORG.to_string(),
                },
                abbr: "O2".to_string(),
                label: "OpenAI 2".to_string(),
                color: "#8b5cf6".to_string(),
                plan: Some("Pro".to_string()),
                live: false,
                usage: Some(usage(vec![limit(
                    LimitKind::WeeklyAll,
                    20.0,
                    true,
                    Some(week_reset),
                )])),
                fetched_at: None,
                state: CodexLoginState::Ok,
                message: None,
                remove_note: None,
            },
        ];
        let mut ollama_view = tray_provider_view(
            TrayProvider::Ollama,
            true,
            "OL",
            "Ollama",
            None,
            Some(ollama_usage),
        );
        ollama_view.credits = Some(Credits {
            left: 212.4,
            allowance: Some(300.0),
            until: Some("2026-12-03T00:00:00Z".parse().expect("until")),
            purchased: Some(0.0),
        });
        snapshot.tray_providers = vec![
            tray_provider_view(
                TrayProvider::Google,
                true,
                "GO",
                "Google",
                None,
                Some(google_usage),
            ),
            tray_provider_view(
                TrayProvider::Codex,
                true,
                "OA",
                "OpenAI",
                Some("#10b981"),
                Some(codex_usage),
            ),
            ollama_view,
        ];

        // Claude tooltip & menu include whole-account 5h/weekly resets and Sonnet model line.
        let claude_tip = provider_tooltip(TrayProvider::Claude, &snapshot, now);
        assert!(claude_tip.contains("week 62 % (resets "), "{claude_tip}");
        assert!(
            claude_tip.contains("\nSonnet week 88 % (resets "),
            "{claude_tip}"
        );
        let claude_menu = provider_menu_entries(TrayProvider::Claude, &snapshot, now);
        assert!(claude_menu.iter().any(|entry| matches!(
            entry,
            MenuEntry::Info { id, text }
                if id == "claude-summary"
                    && text.contains("session 35 % (resets ")
                    && text.contains("week 62 % (resets ")
        )));
        assert!(claude_menu.iter().any(|entry| matches!(
            entry,
            MenuEntry::Info { text, .. } if text.contains("Sonnet week 88 % (resets ")
        )));

        // Codex tooltip includes weekly reset and Spark model line; menu lists clickable logins
        // plus whole-account 5h/weekly reset and per-model info lines.
        let codex_tip = provider_tooltip(TrayProvider::Codex, &snapshot, now);
        assert!(codex_tip.contains("week 48 % (resets "), "{codex_tip}");
        assert!(
            codex_tip.contains("\nGPT-5.3-Codex-Spark week 25 % (resets "),
            "{codex_tip}"
        );
        let codex_menu = provider_menu_entries(TrayProvider::Codex, &snapshot, now);
        assert!(codex_menu.iter().any(|entry| matches!(
            entry,
            MenuEntry::Item { id, text }
                if id == "codex:0f3a6c2e-7b1d-4e9a-8c5f-2d4b6a8e0c13"
                    && text.starts_with("OA  OpenAI   48 % · ")
                    && text.ends_with(" ✓")
        )));
        assert!(codex_menu.iter().any(|entry| matches!(
            entry,
            MenuEntry::Item { id, text }
                if id == "codex:7d2b9e4c-1a3f-4c5e-8b6d-9f0a1c2e3d4b"
                    && text.starts_with("O2  OpenAI 2   20 % · ")
                    && !text.ends_with(" ✓")
        )));
        assert!(codex_menu.iter().any(|entry| matches!(
            entry,
            MenuEntry::Info { id, text }
                if id == "codex-summary"
                    && text.contains("session 12 % (resets ")
                    && text.contains("week 48 % (resets ")
        )));
        assert!(codex_menu.iter().any(|entry| matches!(
            entry,
            MenuEntry::Info { text, .. } if text.contains("GPT-5.3-Codex-Spark week 25 %")
        )));

        // Google tooltip & menu show Gemini + Claude/GPT lines and Connect agy when applicable.
        let google_tip = provider_tooltip(TrayProvider::Google, &snapshot, now);
        assert!(
            google_tip.contains("GO · Google\nGemini — 5h 50 % (resets "),
            "{google_tip}"
        );
        assert!(
            google_tip.contains("\nClaude/GPT — 5h 10 % (resets "),
            "{google_tip}"
        );

        snapshot.tray_providers[0].usage = None;
        snapshot.tray_providers[0].can_connect = true;
        let google_menu = provider_menu_entries(TrayProvider::Google, &snapshot, now);
        assert!(google_menu.iter().any(|entry| matches!(
            entry,
            MenuEntry::Item { id, text } if id == "connect-agy" && text == "Connect agy…"
        )));

        // Ollama tooltip & menu show monthly credits and offline state.
        let ollama_tip = provider_tooltip(TrayProvider::Ollama, &snapshot, now);
        assert!(
            ollama_tip.contains("OL · Ollama — month 29 % ($212.40 of $300 left · resets "),
            "{ollama_tip}"
        );
        snapshot.tray_providers[2].not_running = true;
        let ollama_off = provider_tooltip(TrayProvider::Ollama, &snapshot, now);
        assert_eq!(ollama_off, "OL · Ollama — local server not running");
        let ollama_menu = provider_menu_entries(TrayProvider::Ollama, &snapshot, now);
        assert!(ollama_menu.iter().any(|entry| matches!(
            entry,
            MenuEntry::Info { text, .. } if text.contains("local server not running")
        )));
    }

    #[test]
    fn connected_strip_and_unified_tooltip_and_menu_follow_configured_gauge_order() {
        use super::super::providers_rt::{CodexLoginState, CodexLoginView};
        use seatswap_core::history::AccountRef;
        use seatswap_core::providers::{Credits, CODEX_ORG};
        use seatswap_core::store::{TrayColorMode, TrayGaugeConfig, TrayProvider};

        let now: DateTime<Utc> = "2026-11-10T12:00:00Z".parse().expect("now");
        let sess_reset = now + Duration::minutes(90);
        let week_reset = now + Duration::hours(72);

        let claude_usage = usage(vec![
            limit(LimitKind::Session, 35.0, false, Some(sess_reset)),
            limit(LimitKind::WeeklyAll, 62.0, true, Some(week_reset)),
        ]);
        let codex_usage = usage(vec![
            limit(LimitKind::Session, 12.0, false, Some(sess_reset)),
            limit(LimitKind::WeeklyAll, 48.0, true, Some(week_reset)),
        ]);
        let google_usage = usage(vec![
            Limit {
                kind: LimitKind::Session,
                percent: 50.0,
                severity: Severity::Normal,
                resets_at: Some(sess_reset),
                model: Some("Gemini".to_string()),
                is_active: false,
            },
            Limit {
                kind: LimitKind::WeeklyScoped,
                percent: 20.0,
                severity: Severity::Normal,
                resets_at: Some(week_reset),
                model: Some("Gemini".to_string()),
                is_active: false,
            },
        ]);
        let ollama_usage = usage(vec![Limit {
            kind: LimitKind::Other("monthly_credits".to_string()),
            percent: 29.0,
            severity: Severity::Normal,
            resets_at: Some("2026-12-03T00:00:00Z".parse().expect("until")),
            model: None,
            is_active: true,
        }]);

        let mut snapshot = snapshot_with(
            vec![view(
                "PR",
                "Private",
                true,
                Some(claude_usage),
                LoginState::Ok,
            )],
            None,
        );
        snapshot.codex_logins = vec![CodexLoginView {
            account: AccountRef {
                acc: "0f3a6c2e-7b1d-4e9a-8c5f-2d4b6a8e0c13".to_string(),
                org: CODEX_ORG.to_string(),
            },
            abbr: "OA".to_string(),
            label: "OpenAI".to_string(),
            color: "#10b981".to_string(),
            plan: Some("Plus".to_string()),
            live: true,
            usage: Some(codex_usage.clone()),
            fetched_at: None,
            state: CodexLoginState::Ok,
            message: None,
            remove_note: None,
        }];
        let mut ollama_view = tray_provider_view(
            TrayProvider::Ollama,
            true,
            "OL",
            "Ollama",
            None,
            Some(ollama_usage),
        );
        ollama_view.credits = Some(Credits {
            left: 212.4,
            allowance: Some(300.0),
            until: Some("2026-12-03T00:00:00Z".parse().expect("until")),
            purchased: Some(0.0),
        });
        snapshot.tray_providers = vec![
            tray_provider_view(
                TrayProvider::Google,
                true,
                "GO",
                "Google",
                Some("#10b981"),
                Some(google_usage),
            ),
            tray_provider_view(
                TrayProvider::Codex,
                true,
                "OA",
                "OpenAI",
                Some("#8b5cf6"),
                Some(codex_usage),
            ),
            ollama_view,
        ];

        // 1. Default order: Claude (Account #1e3a8a), Google (Provider #2563eb),
        //    Codex (Provider #111318), Ollama (Provider #f8fafc).
        let gauges_4 = vec![
            TrayGaugeConfig {
                provider: TrayProvider::Claude,
                enabled: true,
                color: TrayColorMode::Account,
            },
            TrayGaugeConfig {
                provider: TrayProvider::Google,
                enabled: true,
                color: TrayColorMode::Provider,
            },
            TrayGaugeConfig {
                provider: TrayProvider::Codex,
                enabled: true,
                color: TrayColorMode::Provider,
            },
            TrayGaugeConfig {
                provider: TrayProvider::Ollama,
                enabled: true,
                color: TrayColorMode::Provider,
            },
        ];
        snapshot.settings = Some(Settings {
            tray_gauges: gauges_4.clone(),
            ..Settings::default()
        });
        assert_eq!(desired_gauges(&snapshot), gauges_4);

        let pixel_at = |rgba: &[u8], width: u32, x: u32, y: u32| -> [u8; 4] {
            let i = ((y as usize * width as usize) + x as usize) * 4;
            [rgba[i], rgba[i + 1], rgba[i + 2], rgba[i + 3]]
        };

        // 4 gauges -> 194×44; disc colour at x = 22, 72, 122, 172 (y = 10 sits cleanly
        // inside the 15 px disc above the centred letters).
        let (strip, width, height) = render_gauge_strip(&gauges_4, &snapshot);
        assert_eq!((width, height), (194, 44));
        assert_eq!(pixel_at(&strip, width, 22, 10), [0x1e, 0x3a, 0x8a, 255]);
        assert_eq!(pixel_at(&strip, width, 72, 10), [0x25, 0x63, 0xeb, 255]);
        assert_eq!(pixel_at(&strip, width, 122, 10), [0x11, 0x13, 0x18, 255]);
        assert_eq!(pixel_at(&strip, width, 172, 10), [0xf8, 0xfa, 0xfc, 255]);

        // 3 gauges -> 144×44.
        let (_, width_3, height_3) = render_gauge_strip(&gauges_4[..3], &snapshot);
        assert_eq!((width_3, height_3), (144, 44));

        // Reordering tray_gauges moves the disc colours across x = 22, 72, 122, 172 immediately.
        let reordered = vec![
            gauges_4[3].clone(), // Ollama
            gauges_4[2].clone(), // Codex
            gauges_4[0].clone(), // Claude
            gauges_4[1].clone(), // Google
        ];
        let (strip_reordered, rw, rh) = render_gauge_strip(&reordered, &snapshot);
        assert_eq!((rw, rh), (194, 44));
        assert_eq!(
            pixel_at(&strip_reordered, rw, 22, 10),
            [0xf8, 0xfa, 0xfc, 255]
        );
        assert_eq!(
            pixel_at(&strip_reordered, rw, 72, 10),
            [0x11, 0x13, 0x18, 255]
        );
        assert_eq!(
            pixel_at(&strip_reordered, rw, 122, 10),
            [0x1e, 0x3a, 0x8a, 255]
        );
        assert_eq!(
            pixel_at(&strip_reordered, rw, 172, 10),
            [0x25, 0x63, 0xeb, 255]
        );

        // Unified tooltip orders provider blocks with "\n\n" in exact gauge order.
        let tip = combined_tooltip(&gauges_4, &snapshot, now);
        let blocks: Vec<&str> = tip.split("\n\n").collect();
        assert_eq!(blocks.len(), 4, "{tip}");
        assert!(blocks[0].starts_with("PR · Private — "), "{tip}");
        assert!(blocks[1].starts_with("GO · Google\nGemini — "), "{tip}");
        assert!(blocks[2].starts_with("OA · OpenAI — "), "{tip}");
        assert!(blocks[3].starts_with("OL · Ollama — "), "{tip}");

        let tip_reordered = combined_tooltip(&reordered, &snapshot, now);
        let blocks_reordered: Vec<&str> = tip_reordered.split("\n\n").collect();
        assert_eq!(blocks_reordered.len(), 4, "{tip_reordered}");
        assert!(blocks_reordered[0].starts_with("OL · Ollama — "));
        assert!(blocks_reordered[1].starts_with("OA · OpenAI — "));
        assert!(blocks_reordered[2].starts_with("PR · Private — "));
        assert!(blocks_reordered[3].starts_with("GO · Google\nGemini — "));

        // Snapshot error edge cases:
        // - Empty gauges -> empty tooltip.
        // - Single Claude gauge -> error line only.
        // - Single non-Claude gauge -> error line followed by provider block.
        // - Multiple gauges -> error line once followed by all gauge blocks without repeating it for Claude.
        let mut err_snapshot = snapshot.clone();
        err_snapshot.error = Some("accounts.json: nope".to_string());
        assert_eq!(combined_tooltip(&[], &err_snapshot, now), "");
        assert_eq!(
            combined_tooltip(&gauges_4[..1], &err_snapshot, now),
            "seatswap — accounts.json: nope"
        );
        let single_google_err = combined_tooltip(&gauges_4[1..2], &err_snapshot, now);
        let single_google_blocks: Vec<&str> = single_google_err.split("\n\n").collect();
        assert_eq!(single_google_blocks.len(), 2, "{single_google_err}");
        assert_eq!(single_google_blocks[0], "seatswap — accounts.json: nope");
        assert!(single_google_blocks[1].starts_with("GO · Google\nGemini — "));

        let err_tip = combined_tooltip(&gauges_4, &err_snapshot, now);
        let err_blocks: Vec<&str> = err_tip.split("\n\n").collect();
        assert_eq!(err_blocks.len(), 5, "{err_tip}");
        assert_eq!(err_blocks[0], "seatswap — accounts.json: nope");
        assert!(err_blocks[1].starts_with("PR · Private — "), "{err_tip}");
        assert_eq!(err_tip.matches("accounts.json: nope").count(), 1);

        // Unified tray text joins non-empty percents in configured order.
        assert_eq!(
            combined_tray_text(&gauges_4, &snapshot, now),
            "62%  50%  48%  29%"
        );
        assert_eq!(
            combined_tray_text(&reordered, &snapshot, now),
            "29%  48%  62%  50%"
        );

        // Unified menu orders provider sections in exact gauge order with separators between them.
        let menu = combined_menu_entries(&gauges_4, &snapshot, now);
        let pos = |entries: &[MenuEntry], target_id: &str| {
            entries
                .iter()
                .position(|e| match e {
                    MenuEntry::Item { id, .. } | MenuEntry::Info { id, .. } => id == target_id,
                    MenuEntry::Separator => false,
                })
                .unwrap_or_else(|| panic!("missing menu id {target_id} in {entries:?}"))
        };
        let p_claude = pos(&menu, "claude-header");
        let p_google = pos(&menu, "google-header");
        let p_codex = pos(&menu, "codex-header");
        let p_ollama = pos(&menu, "ollama-status");
        let p_open = pos(&menu, "open-panel");
        assert!(
            p_claude < p_google && p_google < p_codex && p_codex < p_ollama && p_ollama < p_open
        );
        assert!(matches!(menu[p_google - 1], MenuEntry::Separator));
        assert!(matches!(menu[p_codex - 1], MenuEntry::Separator));
        assert!(matches!(menu[p_ollama - 1], MenuEntry::Separator));
        assert!(matches!(menu[p_open - 1], MenuEntry::Separator));

        let menu_reordered = combined_menu_entries(&reordered, &snapshot, now);
        assert!(
            pos(&menu_reordered, "ollama-status") < pos(&menu_reordered, "codex-header")
                && pos(&menu_reordered, "codex-header") < pos(&menu_reordered, "claude-header")
                && pos(&menu_reordered, "claude-header") < pos(&menu_reordered, "google-header")
        );

        // Usage update without layout change triggers MenuChange::Texts in place.
        let mut updated_snapshot = snapshot.clone();
        updated_snapshot.views[0]
            .usage
            .as_mut()
            .expect("usage")
            .limits[1]
            .percent = 65.0;
        let updated_menu = combined_menu_entries(&gauges_4, &updated_snapshot, now);
        match menu_change(Some(&menu), &updated_menu) {
            MenuChange::Texts(changed) => {
                assert!(changed
                    .iter()
                    .any(|(id, text)| id == "account:id-PR" && text.contains("65 %")));
                assert!(changed
                    .iter()
                    .any(|(id, text)| id == "claude-summary" && text.contains("week 65 %")));
            }
            other => panic!("expected in-place MenuChange::Texts, got {other:?}"),
        }

        // Empty single-Claude section emits no leading separator; multi-gauge empty Claude
        // emits `claude-status`; non-Claude menu without Claude installed omits `add-account`.
        let mut no_claude_views = snapshot.clone();
        no_claude_views.views.clear();
        no_claude_views.active_id = None;
        no_claude_views.live = LiveView::NoLogin;
        let single_empty_claude = combined_menu_entries(&gauges_4[..1], &no_claude_views, now);
        assert!(matches!(
            single_empty_claude.first(),
            Some(MenuEntry::Item { id, .. }) if id == "open-panel"
        ));

        let multi_empty_claude = combined_menu_entries(
            &[gauges_4[0].clone(), gauges_4[3].clone()],
            &no_claude_views,
            now,
        );
        assert!(multi_empty_claude.iter().any(|entry| matches!(
            entry,
            MenuEntry::Info { id, text }
                if id == "claude-status" && text == "Claude — no live account"
        )));

        no_claude_views.claude_not_set_up = true;
        let ollama_only_no_claude = combined_menu_entries(&gauges_4[3..4], &no_claude_views, now);
        assert!(!ollama_only_no_claude
            .iter()
            .any(|entry| matches!(entry, MenuEntry::Item { id, .. } if id == "add-account")));
    }
}
