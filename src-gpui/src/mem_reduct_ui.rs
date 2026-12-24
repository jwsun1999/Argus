//! Minimal GPUI controls and popover for Argus memory reduction.
//!
//! Reads only [`mem_reduct_bridge::ui_state`] and invokes bridge mutators;
//! renders no monitoring charts and accesses no Argus internal snapshot state.

use argus_mem_reduct::CleanMask;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::mem_reduct_bridge::{self, TriggerSource};
use super::widgets::{ButtonExt, Tone};
use super::{Desktop, icon, theme, widgets};

const CLEAN_ITEMS: [(CleanMask, &str, bool); 8] = [
    (CleanMask::WORKING_SET, "工作集", false),
    (CleanMask::SYSTEM_FILE_CACHE, "系统文件缓存", false),
    (
        CleanMask::STANDBY_PRIORITY0_LIST,
        "低优先级备用列表",
        false,
    ),
    (CleanMask::STANDBY_LIST, "全部备用列表", true),
    (CleanMask::MODIFIED_LIST, "修改页列表", true),
    (CleanMask::COMBINE_MEMORY_LISTS, "合并内存列表 (Win10+)", false),
    (CleanMask::REGISTRY_CACHE, "注册表缓存 (Win8.1+)", false),
    (CleanMask::MODIFIED_FILE_CACHE, "已修改文件缓存", true),
];

fn item_label(mask: CleanMask) -> &'static str {
    CLEAN_ITEMS
        .iter()
        .find(|(bit, _, _)| *bit == mask)
        .map_or("未知项", |(_, label, _)| *label)
}

/// Split "清理内存" button + dropdown chevron mounted alongside the Memory page tabs.
pub(in crate::frontend) fn render_toolbar_control(
    desktop: &Desktop,
    tabs: AnyElement,
    _window: &mut Window,
    cx: &mut Context<Desktop>,
) -> AnyElement {
    let state = mem_reduct_bridge::ui_state();
    let p = desktop.nav.palette;
    let in_flight = state.in_flight;
    let popover_open = state.popover_open;

    let clean_button = gpui_kit::base::Button::new("mem-reduct-clean")
        .h(px(26.))
        .px(px(10.))
        .flex()
        .items_center()
        .gap(px(6.))
        .text_size(theme::font(12.5))
        .text_color(p.ink)
        .whitespace_nowrap()
        .rounded_l(px(4.))
        .hover(move |s| s.bg(p.control_hover))
        .active(move |s| s.bg(p.press).text_color(p.muted))
        .inert(in_flight)
        .child(if in_flight {
            desktop.spinner(12., p.accent)
        } else {
            icon("SparkleIcon", p.accent)
                .size(px(13.))
                .flex_shrink_0()
                .into_any_element()
        })
        .child(if in_flight { "清理中…" } else { "清理内存" })
        .on_click(cx.listener(|this, _, _, cx| {
            mem_reduct_bridge::trigger_clean(this, TriggerSource::Manual, cx);
        }))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());

    let chevron = if popover_open {
        "ChevronUp"
    } else {
        "ChevronDown"
    };
    let toggle_button = gpui_kit::base::Button::new("mem-reduct-toggle")
        .h(px(26.))
        .w(px(24.))
        .flex()
        .items_center()
        .justify_center()
        .rounded_r(px(4.))
        .border_l_1()
        .border_color(p.stroke)
        .hover(move |s| s.bg(p.control_hover))
        .active(move |s| s.bg(p.press))
        .accessibility_label("内存清理选项")
        .child(icon(chevron, p.muted).size(px(12.)).flex_shrink_0())
        .on_click(cx.listener(|_, _, _, cx| {
            mem_reduct_bridge::toggle_popover();
            cx.notify();
        }))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());

    let split = div()
        .relative()
        .flex()
        .flex_shrink_0()
        .items_center()
        .h(px(28.))
        .rounded(px(4.))
        .border_1()
        .border_color(p.stroke)
        .bg(p.control_face)
        .child(widgets::control_edge(&p))
        .child(clean_button)
        .child(toggle_button)
        .child(
            canvas(
                |bounds, _, _| {
                    mem_reduct_bridge::set_anchor_bounds(bounds);
                },
                |_, _, _, _| {},
            )
            .absolute()
            .inset_0(),
        );

    div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap(px(10.))
        .child(tabs)
        .child(split)
        .into_any_element()
}

/// Floating configuration popover rendered above page content and charts.
pub(in crate::frontend) fn render_popover_overlay(
    desktop: &Desktop,
    window: &mut Window,
    cx: &mut Context<Desktop>,
) -> Option<AnyElement> {
    let state = mem_reduct_bridge::ui_state();
    if !state.popover_open {
        return None;
    }

    let p = desktop.nav.palette;
    let viewport = window.viewport_size();
    let panel_width = px(340.).min(viewport.width - px(24.));
    let max_height = (viewport.height - px(24.)).max(px(200.));
    let margin = px(12.);

    let (top, left) = if let Some(anchor) = state.anchor_bounds {
        let desired_left = anchor.right() - panel_width;
        let left = desired_left
            .max(margin)
            .min(viewport.width - panel_width - margin);
        let top = (anchor.bottom() + px(6.))
            .max(margin)
            .min((viewport.height - px(260.)).max(margin));
        (top, left)
    } else {
        (px(80.), (viewport.width - panel_width - margin).max(margin))
    };

    let elevation_badge = div()
        .px(px(6.))
        .py(px(2.))
        .rounded(px(4.))
        .bg(if state.elevated {
            p.accent.opacity(0.14)
        } else {
            p.layer_strong
        })
        .text_size(theme::font(11.))
        .text_color(if state.elevated { p.accent } else { p.muted })
        .child(if state.elevated {
            "管理员"
        } else {
            "需 UAC 提权"
        });

    let header = div()
        .flex()
        .items_center()
        .justify_between()
        .pb(px(8.))
        .border_b_1()
        .border_color(p.stroke)
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .child(
                    div()
                        .text_size(theme::font(13.5))
                        .font_weight(theme::LABEL_WEIGHT)
                        .text_color(p.ink)
                        .child("内存清理"),
                )
                .child(elevation_badge),
        )
        .child(
            desktop
                .btn_small("mem-reduct-close", "", Some("DismissIcon"), Tone::Ghost)
                .accessibility_label("关闭")
                .on_click(cx.listener(|_, _, _, cx| {
                    mem_reduct_bridge::set_popover_open(false);
                    cx.notify();
                })),
        );

    let checkboxes = div()
        .flex()
        .flex_col()
        .gap(px(4.))
        .py(px(8.))
        .children(CLEAN_ITEMS.iter().enumerate().map(|(idx, (bit, name, heavy))| {
            let checked = state.config.mask.contains(*bit);
            let bit = *bit;
            div()
                .id(SharedString::from(format!("mem-reduct-item-{idx}")))
                .flex()
                .items_center()
                .justify_between()
                .px(px(6.))
                .py(px(4.))
                .rounded(px(4.))
                .cursor_pointer()
                .hover(move |s| s.bg(p.hover))
                .on_click(cx.listener(move |_, _, _, cx| {
                    mem_reduct_bridge::toggle_mask_bit(bit);
                    cx.notify();
                }))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .child(
                            div()
                                .size(px(15.))
                                .flex_shrink_0()
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded(px(3.))
                                .border_1()
                                .border_color(if checked { p.accent } else { p.stroke_strong })
                                .bg(if checked { p.accent } else { p.control_face })
                                .when(checked, |d| {
                                    d.child(icon("CheckIcon", p.on_accent).size(px(11.)))
                                }),
                        )
                        .child(
                            div()
                                .text_size(theme::font(12.5))
                                .text_color(p.ink)
                                .child(*name),
                        ),
                )
                .when(*heavy, |d| {
                    d.child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(3.))
                            .text_size(theme::font(11.))
                            .text_color(p.danger)
                            .child(icon("WarningIcon", p.danger).size(px(11.)))
                            .child("可能短暂卡顿"),
                    )
                })
        }));

    let auto_section = div()
        .flex()
        .flex_col()
        .gap(px(8.))
        .pt(px(8.))
        .border_t_1()
        .border_color(p.stroke)
        .when(!state.elevated, |d| {
            d.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .px(px(8.))
                    .py(px(6.))
                    .rounded(px(4.))
                    .bg(p.layer_strong)
                    .text_size(theme::font(11.5))
                    .text_color(p.muted)
                    .child(icon("ShieldIcon", p.muted).size(px(13.)).flex_shrink_0())
                    .child("自动静默清理需以管理员身份运行"),
            )
        })
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.))
                .child(
                    div()
                        .text_size(theme::font(12.5))
                        .text_color(p.ink)
                        .child("占用超过阈值自动清理"),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(4.))
                        .child(
                            desktop
                                .btn_small("mem-reduct-thr-dec", "-", None, Tone::Plain)
                                .on_click(cx.listener(|_, _, _, cx| {
                                    mem_reduct_bridge::step_auto_threshold(-5);
                                    cx.notify();
                                })),
                        )
                        .child(
                            div()
                                .min_w(px(34.))
                                .text_center()
                                .text_size(theme::font(12.))
                                .text_color(p.ink)
                                .child(format!("{}%", state.config.auto_threshold_percent)),
                        )
                        .child(
                            desktop
                                .btn_small("mem-reduct-thr-inc", "+", None, Tone::Plain)
                                .on_click(cx.listener(|_, _, _, cx| {
                                    mem_reduct_bridge::step_auto_threshold(5);
                                    cx.notify();
                                })),
                        )
                        .child(desktop.switch(
                            "mem-reduct-thr-sw",
                            "占用阈值自动清理",
                            state.config.auto_threshold_enabled,
                            false,
                            |_, on, _, cx| {
                                mem_reduct_bridge::set_auto_threshold_enabled(on);
                                cx.notify();
                            },
                            window,
                            cx,
                        )),
                ),
        )
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.))
                .child(
                    div()
                        .text_size(theme::font(12.5))
                        .text_color(p.ink)
                        .child("定时自动清理"),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(4.))
                        .child(
                            desktop
                                .btn_small("mem-reduct-int-dec", "-", None, Tone::Plain)
                                .on_click(cx.listener(|_, _, _, cx| {
                                    mem_reduct_bridge::step_auto_interval(-5);
                                    cx.notify();
                                })),
                        )
                        .child(
                            div()
                                .min_w(px(48.))
                                .text_center()
                                .text_size(theme::font(12.))
                                .text_color(p.ink)
                                .child(format!("{} 分钟", state.config.auto_interval_minutes)),
                        )
                        .child(
                            desktop
                                .btn_small("mem-reduct-int-inc", "+", None, Tone::Plain)
                                .on_click(cx.listener(|_, _, _, cx| {
                                    mem_reduct_bridge::step_auto_interval(5);
                                    cx.notify();
                                })),
                        )
                        .child(desktop.switch(
                            "mem-reduct-int-sw",
                            "定时自动清理",
                            state.config.auto_interval_enabled,
                            false,
                            |_, on, _, cx| {
                                mem_reduct_bridge::set_auto_interval_enabled(on);
                                cx.notify();
                            },
                            window,
                            cx,
                        )),
                ),
        )
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.))
                .child(
                    div()
                        .text_size(theme::font(12.5))
                        .text_color(p.ink)
                        .child("全局快捷键"),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .child(
                            div()
                                .id("mem-reduct-hotkey-preset")
                                .px(px(6.))
                                .py(px(2.))
                                .rounded(px(4.))
                                .border_1()
                                .border_color(p.stroke_strong)
                                .bg(p.control_face)
                                .cursor_pointer()
                                .text_size(theme::font(11.5))
                                .text_color(p.ink)
                                .hover(move |s| s.bg(p.control_hover))
                                .on_click(cx.listener(|_, _, _, cx| {
                                    mem_reduct_bridge::cycle_hotkey_preset();
                                    cx.notify();
                                }))
                                .child(state.config.hotkey.clone()),
                        )
                        .child(desktop.switch(
                            "mem-reduct-hotkey-sw",
                            "全局清理快捷键",
                            state.config.hotkey_enabled,
                            false,
                            |_, on, _, cx| {
                                mem_reduct_bridge::set_hotkey_enabled(on);
                                cx.notify();
                            },
                            window,
                            cx,
                        )),
                ),
        )
        .when_some(state.hotkey_error, |d, err| {
            d.child(
                div()
                    .text_size(theme::font(11.))
                    .text_color(p.danger)
                    .child(err),
            )
        });

    let last_section = if let Some(last) = state.last {
        let summary_line = if last.cancelled {
            format!("{} · 已取消提权请求", last.timestamp)
        } else if let Some(err) = last.error.as_deref() {
            format!("{} · 失败：{err}", last.timestamp)
        } else {
            let freed = last
                .freed_bytes
                .map(|b| theme::memory(b as f64))
                .unwrap_or_else(|| "待刷新".to_owned());
            let load = last
                .after_load_percent
                .map(|after| format!("{:.1}% → {:.1}%", last.before_load_percent, after))
                .unwrap_or_else(|| format!("{:.1}%", last.before_load_percent));
            format!(
                "{} · 释放 {freed} · {load} · {} ms",
                last.timestamp, last.elapsed_ms
            )
        };
        let has_steps = !last.steps.is_empty();
        div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .pt(px(8.))
            .mt(px(8.))
            .border_t_1()
            .border_color(p.stroke)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(theme::font(11.5))
                            .font_weight(theme::LABEL_WEIGHT)
                            .text_color(p.muted)
                            .child("最近一次清理"),
                    )
                    .when(has_steps, |d| {
                        d.child(
                            desktop
                                .btn_small(
                                    "mem-reduct-details-toggle",
                                    if state.details_expanded {
                                        "收起详情"
                                    } else {
                                        "查看 NTSTATUS"
                                    },
                                    None,
                                    Tone::Ghost,
                                )
                                .on_click(cx.listener(|_, _, _, cx| {
                                    mem_reduct_bridge::toggle_details();
                                    cx.notify();
                                })),
                        )
                    }),
            )
            .child(
                div()
                    .text_size(theme::font(12.))
                    .text_color(p.ink)
                    .child(summary_line),
            )
            .when(state.details_expanded && has_steps, |d| {
                d.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(3.))
                        .p(px(6.))
                        .rounded(px(4.))
                        .bg(p.layer_strong)
                        .children(last.steps.into_iter().map(|step| {
                            let status = if step.skipped {
                                "已跳过".to_owned()
                            } else {
                                format!("0x{:08X}", step.ntstatus as u32)
                            };
                            let color = if step.skipped {
                                p.muted
                            } else if step.ntstatus == 0 {
                                p.accent
                            } else {
                                p.danger
                            };
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(px(8.))
                                .text_size(theme::font(11.))
                                .child(div().text_color(p.ink).child(item_label(step.item)))
                                .child(
                                    div()
                                        .text_color(color)
                                        .child(match step.detail {
                                            Some(detail) if step.skipped || step.ntstatus != 0 => {
                                                format!("{status} ({detail})")
                                            }
                                            _ => status,
                                        }),
                                )
                        })),
                )
            })
            .into_any_element()
    } else {
        div()
            .pt(px(8.))
            .mt(px(8.))
            .border_t_1()
            .border_color(p.stroke)
            .text_size(theme::font(11.5))
            .text_color(p.muted)
            .child("尚未执行过内存清理")
            .into_any_element()
    };

    let panel = div()
        .id("mem-reduct-popover")
        .absolute()
        .left(left)
        .top(top)
        .w(panel_width)
        .max_h(max_height)
        .overflow_y_scroll()
        .p(px(12.))
        .rounded(px(8.))
        .border_1()
        .border_color(p.stroke_strong)
        .bg(p.flyout)
        .shadow(widgets::flyout_shadow(p.dark))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_scroll(|_, _, cx| cx.stop_propagation())
        .child(header)
        .child(checkboxes)
        .child(auto_section)
        .child(last_section);

    Some(
        deferred(
            anchored().position(point(px(0.), px(0.))).child(
                div()
                    .id("mem-reduct-scrim")
                    .w(viewport.width)
                    .h(viewport.height)
                    .occlude()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|_, _, _, cx| {
                            mem_reduct_bridge::set_popover_open(false);
                            cx.notify();
                        }),
                    )
                    .child(panel),
            ),
        )
        .with_priority(gpui_kit::base::POPUP_PRIORITY + 1)
        .into_any_element(),
    )
}
