//! 设置中心各分页内容绘制模块。
//!
//! 按侧边栏分页拆分为 7 个独立函数：
//! - 系统（开机自启、历史条数、数据目录、自动保存开关、配置导入/导出与脱敏备份）；
//! - 截图与贴图（快捷键引导、吸附模式、贴图光晕背景/双击行为/置顶、取色历史板与清空）；
//! - 标注（6 格自定义快捷色板、默认线宽/字号/圆角/文字描边、默认平铺水印样式与重置）；
//! - 保存（自动保存开关、目录浏览/打开、日期时间与时间戳命名格式、前缀实时预览）；
//! - 文字识别（引擎切换与就绪状态、本地自动检测、路径浏览、AI 接口与 API Key 显示切换小眼睛）；
//! - 快捷键（全局热键录制与重置、最新全量内置快捷键参考表）；
//! - 关于（版本特性、GitHub Releases 一键检查更新与数据目录入口）。

use rustpin_core::PhysicalRect;
use rustpin_ocr::create_engine;
use rustpin_platform::MAX_EXTRA_CAPTURE_HOTKEYS;

use crate::canvas::COLOR_PALETTE;
use crate::config::{AnnotationPrefs, AppConfig};
use crate::floating_ui::{
    draw_modern_button, draw_modern_input, draw_panel_card, ButtonStyle, ButtonVariant,
};
use crate::text::{TextAlign, TextRun, TextStyle};
use crate::theme::{
    ACCENT, DANGER, PANEL_CANVAS_BG, PANEL_DIVIDER, SUCCESS_SOFT, SUCCESS_TEXT, TEXT_HINT,
    TOOLBAR_BORDER, TOOLBAR_HOVER, TOOLBAR_ICON, TOOLTIP_KEY_BG,
};
use crate::updater::CURRENT_VERSION;

use super::controls::{draw_mini_checkerboard, parse_swatch_color, InputAccessory, PageCtx};
use super::{
    ActiveHotkeys, ControlId, DropdownId, HitItem, HotkeyTarget, InputId, SettingsTab,
    AI_PROTOCOL_OPTIONS, ANNO_CORNER_RADIUS_OPTIONS, ANNO_TEXT_SIZE_OPTIONS,
    ANNO_THICKNESS_OPTIONS, HISTORY_LIMIT_OPTIONS, OCR_OPTIONS, PIN_CARD_STYLE_OPTIONS,
    PIN_DBLCLK_OPTIONS, SAVE_NAME_FORMAT_OPTIONS, SNAP_MODE_OPTIONS, UPDATE_SOURCE_OPTIONS,
    WATERMARK_ANGLE_OPTIONS, WATERMARK_OPACITY_OPTIONS,
};

/// 供分页绘制只读访问的运行时状态视图（解耦对 `SettingsState` 内部可变字段的借用冲突）。
pub(super) struct TabView<'a> {
    pub config: &'a AppConfig,
    pub active_hotkeys: &'a ActiveHotkeys,
    pub recording_hotkey: Option<HotkeyTarget>,
    pub show_ai_api_key: bool,
    pub ai_testing: bool,
    pub ai_test_status: Option<&'a (bool, String)>,
    pub update_checking: bool,
    pub update_installing: bool,
    pub update_available: Option<&'a str>,
    pub download_progress: Option<crate::updater::DownloadProgress>,
    pub update_status: Option<&'a (bool, String, Option<String>)>,
}

/// 分发绘制当前激活的设置分页，返回内容区底部的逻辑 Y 坐标（用于计算滚动高度）。
pub(super) fn render_active_tab(
    tab: SettingsTab,
    ctx: &mut PageCtx<'_, '_>,
    view: &TabView<'_>,
    start_y: i32,
) -> i32 {
    match tab {
        SettingsTab::System => render_system_tab(ctx, view, start_y),
        SettingsTab::Capture => render_capture_tab(ctx, view, start_y),
        SettingsTab::Annotation => render_annotation_tab(ctx, view, start_y),
        SettingsTab::Save => render_save_tab(ctx, view, start_y),
        SettingsTab::Ocr => render_ocr_tab(ctx, view, start_y),
        SettingsTab::Shortcuts => render_shortcuts_tab(ctx, view, start_y),
        SettingsTab::About => render_about_tab(ctx, view, start_y),
    }
}

fn render_system_tab(ctx: &mut PageCtx<'_, '_>, view: &TabView<'_>, mut cy: i32) -> i32 {
    let pt = ctx.pt;
    let s = ctx.scale();
    let cfg = view.config;
    let ix = ctx.inner_x();

    // 第一分区：系统常规
    let card1_h = pt.card_pad_y * 2 + pt.row_h * 4;
    draw_panel_card(
        ctx.surface,
        PhysicalRect::new(ctx.content_x, cy, ctx.content_w as u32, card1_h as u32),
        pt,
    );
    let mut ry = cy + pt.card_pad_y;

    ctx.checkbox_row(
        ry,
        "开机后自动启动 RustPin（当前用户）",
        true,
        cfg.auto_start,
        ControlId::CheckAutoStart,
        true,
    );
    ry += pt.row_h;

    let limit_label = HISTORY_LIMIT_OPTIONS
        .iter()
        .find(|(v, _)| *v == cfg.history_limit)
        .map(|(_, l)| *l)
        .unwrap_or("保留 50 条（推荐）");
    ctx.dropdown_row(
        ry,
        "截图历史保留条数",
        limit_label,
        DropdownId::HistoryLimit,
        true,
    );
    ry += pt.row_h;

    let lbl_w = (128.0 * s).round() as i32;
    let browse_w = (70.0 * s).round() as i32;
    let open_w = (62.0 * s).round() as i32;
    let reset_dir_w = (82.0 * s).round() as i32;
    let gap = (8.0 * s).round() as i32;
    let is_custom_dir = AppConfig::is_custom_data_dir();
    let dir_box_w = (ctx.inner_w() - lbl_w - browse_w - open_w - reset_dir_w - gap * 3).max(96);
    ctx.texts.push(TextRun {
        x: ix,
        y: ry,
        width: lbl_w,
        height: pt.row_h,
        text: "配置与数据目录".into(),
        style: TextStyle::UiBody,
        align: TextAlign::Left,
        color: TOOLBAR_ICON,
    });
    let dir_box = PhysicalRect::new(
        ix + lbl_w,
        ry + (pt.row_h - pt.dropdown_h) / 2,
        dir_box_w as u32,
        pt.dropdown_h as u32,
    );
    draw_modern_input(
        ctx.surface,
        dir_box,
        &AppConfig::app_data_dir().to_string_lossy(),
        false,
        false,
        pt,
        ctx.texts,
    );
    let browse_rc = PhysicalRect::new(
        dir_box.right() + gap,
        dir_box.y,
        browse_w as u32,
        pt.dropdown_h as u32,
    );
    draw_modern_button(
        ctx.surface,
        browse_rc,
        "更改...",
        ButtonStyle {
            variant: ButtonVariant::Secondary,
            hovered: ctx.hovered == Some(ControlId::BrowseDataDir),
            disabled: false,
        },
        pt,
        ctx.texts,
    );
    ctx.hits.push(HitItem {
        id: ControlId::BrowseDataDir,
        rect: browse_rc,
    });
    let open_rc = PhysicalRect::new(
        browse_rc.right() + gap,
        dir_box.y,
        open_w as u32,
        pt.dropdown_h as u32,
    );
    draw_modern_button(
        ctx.surface,
        open_rc,
        "打开",
        ButtonStyle {
            variant: ButtonVariant::Primary,
            hovered: ctx.hovered == Some(ControlId::OpenConfigDir),
            disabled: false,
        },
        pt,
        ctx.texts,
    );
    ctx.hits.push(HitItem {
        id: ControlId::OpenConfigDir,
        rect: open_rc,
    });
    let reset_dir_rc = PhysicalRect::new(
        open_rc.right() + gap,
        dir_box.y,
        reset_dir_w as u32,
        pt.dropdown_h as u32,
    );
    draw_modern_button(
        ctx.surface,
        reset_dir_rc,
        "恢复默认",
        ButtonStyle {
            variant: ButtonVariant::Secondary,
            hovered: ctx.hovered == Some(ControlId::ResetDataDir),
            disabled: !is_custom_dir,
        },
        pt,
        ctx.texts,
    );
    if is_custom_dir {
        ctx.hits.push(HitItem {
            id: ControlId::ResetDataDir,
            rect: reset_dir_rc,
        });
    }
    ctx.draw_row_divider(ry, pt.row_h);
    ry += pt.row_h;

    ctx.info_row(
        ry,
        "数据目录内容",
        "统一存放 config.toml、截图历史（history/）与错误日志（error.log），更改时自动迁移",
        false,
    );
    cy += card1_h + (24.0 * s).round() as i32;

    // 第二分区：剪贴板与工作流
    ctx.draw_section_title(cy, "剪贴板与工作流");
    cy += (42.0 * s).round() as i32;

    let card2_h = pt.card_pad_y * 2 + pt.row_h * 2;
    draw_panel_card(
        ctx.surface,
        PhysicalRect::new(ctx.content_x, cy, ctx.content_w as u32, card2_h as u32),
        pt,
    );
    let mut ry2 = cy + pt.card_pad_y;
    ctx.checkbox_row(
        ry2,
        "复制或贴图时同步自动保存 PNG 到本地目录",
        false,
        cfg.auto_save,
        ControlId::CheckAutoSave,
        true,
    );
    ry2 += pt.row_h;
    ctx.info_row(
        ry2,
        "剪贴板图像格式",
        "CF_DIBV5 + PNG 双格式（兼容透明通道与现代应用）",
        false,
    );
    cy += card2_h + (24.0 * s).round() as i32;

    // 第三分区：配置导入与导出
    ctx.draw_section_title(cy, "配置备份与迁移");
    cy += (42.0 * s).round() as i32;

    let card3_h = pt.card_pad_y * 2 + pt.row_h * 2;
    draw_panel_card(
        ctx.surface,
        PhysicalRect::new(ctx.content_x, cy, ctx.content_w as u32, card3_h as u32),
        pt,
    );
    let mut ry3 = cy + pt.card_pad_y;

    let gap = (10.0 * s).round() as i32;
    let exp_w = (108.0 * s).round() as i32;
    let safe_w = (132.0 * s).round() as i32;
    let imp_w = (108.0 * s).round() as i32;
    let exp_rc = PhysicalRect::new(
        ix,
        ry3 + (pt.row_h - pt.btn_h) / 2,
        exp_w as u32,
        pt.btn_h as u32,
    );
    let safe_rc = PhysicalRect::new(
        exp_rc.right() + gap,
        exp_rc.y,
        safe_w as u32,
        pt.btn_h as u32,
    );
    let imp_rc = PhysicalRect::new(
        safe_rc.right() + gap,
        exp_rc.y,
        imp_w as u32,
        pt.btn_h as u32,
    );
    draw_modern_button(
        ctx.surface,
        exp_rc,
        "导出配置",
        ButtonStyle {
            variant: ButtonVariant::Primary,
            hovered: ctx.hovered == Some(ControlId::ExportConfig),
            disabled: false,
        },
        pt,
        ctx.texts,
    );
    draw_modern_button(
        ctx.surface,
        safe_rc,
        "脱敏导出（去密钥）",
        ButtonStyle {
            variant: ButtonVariant::Secondary,
            hovered: ctx.hovered == Some(ControlId::ExportConfigRedacted),
            disabled: false,
        },
        pt,
        ctx.texts,
    );
    draw_modern_button(
        ctx.surface,
        imp_rc,
        "导入配置",
        ButtonStyle {
            variant: ButtonVariant::Secondary,
            hovered: ctx.hovered == Some(ControlId::ImportConfig),
            disabled: false,
        },
        pt,
        ctx.texts,
    );
    ctx.hits.push(HitItem {
        id: ControlId::ExportConfig,
        rect: exp_rc,
    });
    ctx.hits.push(HitItem {
        id: ControlId::ExportConfigRedacted,
        rect: safe_rc,
    });
    ctx.hits.push(HitItem {
        id: ControlId::ImportConfig,
        rect: imp_rc,
    });
    ctx.draw_row_divider(ry3, pt.row_h);
    ry3 += pt.row_h;
    ctx.info_row(
        ry3,
        "迁移说明",
        "完整导出快捷键、标注样式、自定义色板与 OCR 配置；脱敏导出自动清除 API Key",
        false,
    );
    cy + card3_h
}

fn render_capture_tab(ctx: &mut PageCtx<'_, '_>, view: &TabView<'_>, mut cy: i32) -> i32 {
    let pt = ctx.pt;
    let s = ctx.scale();
    let cfg = view.config;

    // 卡片 1：截图检测与引导
    let card1_h = pt.card_pad_y * 2 + pt.row_h * 3;
    draw_panel_card(
        ctx.surface,
        PhysicalRect::new(ctx.content_x, cy, ctx.content_w as u32, card1_h as u32),
        pt,
    );
    let mut ry = cy + pt.card_pad_y;

    ctx.checkbox_row(
        ry,
        "唤起截图时在屏幕角落显示自动避让的全局快捷键提示卡",
        true,
        cfg.show_shortcut_guide,
        ControlId::CheckShowGuide,
        true,
    );
    ry += pt.row_h;

    let snap_label = SNAP_MODE_OPTIONS
        .iter()
        .find(|(v, _)| *v == cfg.default_window_snap)
        .map(|(_, l)| *l)
        .unwrap_or("智能最小 UI 元素（推荐）");
    ctx.dropdown_row(
        ry,
        "默认元素吸附模式",
        snap_label,
        DropdownId::SnapMode,
        true,
    );
    ry += pt.row_h;

    ctx.info_row(
        ry,
        "屏幕抓取管线",
        "DXGI Desktop Duplication（HDR 才走 FP16+ACES，自动回退 GDI）",
        false,
    );
    cy += card1_h + (24.0 * s).round() as i32;

    // 卡片 2：桌面贴图行为与光晕边框外观
    ctx.draw_section_title(cy, "桌面贴图");
    cy += (42.0 * s).round() as i32;

    let card2_h = pt.card_pad_y * 2 + pt.row_h * 4;
    draw_panel_card(
        ctx.surface,
        PhysicalRect::new(ctx.content_x, cy, ctx.content_w as u32, card2_h as u32),
        pt,
    );
    let mut ry2 = cy + pt.card_pad_y;

    let pin_style_label = PIN_CARD_STYLE_OPTIONS
        .iter()
        .find(|(k, _)| *k == cfg.pin_card_style)
        .map(|(_, l)| *l)
        .unwrap_or("蓝光晕阴影（推荐）");
    ctx.dropdown_row(
        ry2,
        "贴图边框与光晕",
        pin_style_label,
        DropdownId::PinCardStyle,
        true,
    );
    ry2 += pt.row_h;

    let pin_dbl_label = PIN_DBLCLK_OPTIONS
        .iter()
        .find(|(k, _)| *k == cfg.pin_double_click)
        .map(|(_, l)| *l)
        .unwrap_or("关闭贴图（默认）");
    ctx.dropdown_row(
        ry2,
        "双击贴图操作",
        pin_dbl_label,
        DropdownId::PinDoubleClick,
        true,
    );
    ry2 += pt.row_h;

    ctx.checkbox_row(
        ry2,
        "新建贴图时默认窗口置顶（右键菜单可单独取消置顶）",
        false,
        cfg.pin_default_topmost,
        ControlId::CheckPinTopmost,
        true,
    );
    ry2 += pt.row_h;

    ctx.info_row(
        ry2,
        "交互快捷键",
        "滚轮缩放 20%–500% · Ctrl+滚轮调透明度 · 右键二次标注 / OCR",
        false,
    );
    cy += card2_h + (24.0 * s).round() as i32;

    // 卡片 3：取色历史板（最近 10 个取色记录 + 一键清空）
    let title_row_h = (30.0 * s).round() as i32;
    ctx.texts.push(TextRun {
        x: ctx.content_x,
        y: cy,
        width: (ctx.content_w - (96.0 * s).round() as i32).max(120),
        height: title_row_h,
        text: "取色历史板（点击色卡一键复制）".into(),
        style: TextStyle::UiTitle,
        align: TextAlign::Left,
        color: TOOLBAR_ICON,
    });
    if !cfg.recent_colors.is_empty() {
        let clr_w = (76.0 * s).round() as i32;
        let clr_h = (28.0 * s).round() as i32;
        let clr_rc = PhysicalRect::new(
            ctx.content_x + ctx.content_w - clr_w,
            cy + (title_row_h - clr_h) / 2,
            clr_w as u32,
            clr_h as u32,
        );
        draw_modern_button(
            ctx.surface,
            clr_rc,
            "清空记录",
            ButtonStyle {
                variant: ButtonVariant::Secondary,
                hovered: ctx.hovered == Some(ControlId::ClearRecentColors),
                disabled: false,
            },
            pt,
            ctx.texts,
        );
        ctx.hits.push(HitItem {
            id: ControlId::ClearRecentColors,
            rect: clr_rc,
        });
    }
    cy += (42.0 * s).round() as i32;

    if cfg.recent_colors.is_empty() {
        let card3_h = pt.card_pad_y * 2 + pt.row_h;
        draw_panel_card(
            ctx.surface,
            PhysicalRect::new(ctx.content_x, cy, ctx.content_w as u32, card3_h as u32),
            pt,
        );
        ctx.info_row(
            cy + pt.card_pad_y,
            "暂无取色记录",
            "截图时按 C 键复制颜色后会自动记录最近 10 个色值",
            false,
        );
        cy + card3_h
    } else {
        let cols = 2i32;
        let count = cfg.recent_colors.len().min(10) as i32;
        let rows = (count + cols - 1) / cols;
        let chip_h = (36.0 * s).round() as i32;
        let chip_gap = (10.0 * s).round() as i32;
        let chip_w = ((ctx.inner_w() - chip_gap * (cols - 1)) / cols).max(120);
        let card3_h = pt.card_pad_y * 2 + rows * chip_h + (rows - 1).max(0) * chip_gap;
        draw_panel_card(
            ctx.surface,
            PhysicalRect::new(ctx.content_x, cy, ctx.content_w as u32, card3_h as u32),
            pt,
        );
        for (idx, color_str) in cfg.recent_colors.iter().take(10).enumerate() {
            let r = idx as i32 / cols;
            let c = idx as i32 % cols;
            let cx = ctx.inner_x() + c * (chip_w + chip_gap);
            let chip_y = cy + pt.card_pad_y + r * (chip_h + chip_gap);
            let chip_rc = PhysicalRect::new(cx, chip_y, chip_w as u32, chip_h as u32);
            let is_hov = ctx.hovered == Some(ControlId::RecentColor(idx));
            ctx.surface.fill_rounded_rect(
                chip_rc,
                8.0 * s,
                if is_hov {
                    TOOLBAR_HOVER
                } else {
                    PANEL_CANVAS_BG
                },
            );
            ctx.surface.stroke_rounded_rect(
                chip_rc,
                8.0 * s,
                1.0,
                if is_hov { ACCENT } else { TOOLBAR_BORDER },
            );
            let sw = parse_swatch_color(color_str).unwrap_or(ACCENT);
            let dot_r = 8.0 * s;
            let dot_cx = cx as f32 + (18.0 * s);
            let dot_cy = chip_y as f32 + chip_h as f32 * 0.5;
            ctx.surface.fill_circle(dot_cx, dot_cy, dot_r, sw);
            ctx.surface
                .stroke_circle(dot_cx, dot_cy, dot_r, 1.0, TOOLBAR_BORDER);
            ctx.texts.push(TextRun {
                x: cx + (34.0 * s).round() as i32,
                y: chip_y,
                width: (chip_w - (44.0 * s).round() as i32).max(60),
                height: chip_h,
                text: color_str.clone(),
                style: TextStyle::MonoSemibold,
                align: TextAlign::LeftEllipsis,
                color: TOOLBAR_ICON,
            });
            ctx.hits.push(HitItem {
                id: ControlId::RecentColor(idx),
                rect: chip_rc,
            });
        }
        cy + card3_h
    }
}

fn render_annotation_tab(ctx: &mut PageCtx<'_, '_>, view: &TabView<'_>, mut cy: i32) -> i32 {
    let pt = ctx.pt;
    let s = ctx.scale();
    let anno = &view.config.annotation;
    let ix = ctx.inner_x();

    // 卡片 1：自定义 6 格色板与默认描边参数
    let card1_h = pt.card_pad_y * 2 + pt.row_h * 5;
    draw_panel_card(
        ctx.surface,
        PhysicalRect::new(ctx.content_x, cy, ctx.content_w as u32, card1_h as u32),
        pt,
    );
    let mut ry = cy + pt.card_pad_y;

    let left_w = (150.0 * s).round() as i32;
    ctx.texts.push(TextRun {
        x: ix,
        y: ry,
        width: left_w,
        height: pt.row_h,
        text: "自定义快捷色板".into(),
        style: TextStyle::UiBody,
        align: TextAlign::Left,
        color: TOOLBAR_ICON,
    });
    let sw_sz = (24.0 * s).round() as i32;
    let sw_gap = (8.0 * s).round() as i32;
    let sw_y = ry + (pt.row_h - sw_sz) / 2;
    for (i, &col) in anno.palette.iter().enumerate() {
        let sx = ix + left_w + i as i32 * (sw_sz + sw_gap);
        let sw_rc = PhysicalRect::new(sx, sw_y, sw_sz as u32, sw_sz as u32);
        if col.a < 255 {
            draw_mini_checkerboard(ctx.surface, sw_rc, s);
        }
        ctx.surface.fill_rounded_rect(sw_rc, 5.0 * s, col);
        ctx.surface
            .stroke_rounded_rect(sw_rc, 5.0 * s, 1.0, TOOLBAR_BORDER);
    }
    let rp_w = (112.0 * s).round() as i32;
    let rp_rc = PhysicalRect::new(
        ctx.content_x + ctx.content_w - pt.card_pad_x - rp_w,
        ry + (pt.row_h - pt.btn_h) / 2,
        rp_w as u32,
        pt.btn_h as u32,
    );
    draw_modern_button(
        ctx.surface,
        rp_rc,
        "恢复默认色板",
        ButtonStyle {
            variant: ButtonVariant::Secondary,
            hovered: ctx.hovered == Some(ControlId::ResetPalette),
            disabled: anno.palette == COLOR_PALETTE,
        },
        pt,
        ctx.texts,
    );
    ctx.hits.push(HitItem {
        id: ControlId::ResetPalette,
        rect: rp_rc,
    });
    ctx.draw_row_divider(ry, pt.row_h);
    ry += pt.row_h;

    let thick_custom = format!("{} px（自定义）", anno.thickness);
    let thick_label = ANNO_THICKNESS_OPTIONS
        .iter()
        .find(|(v, _)| *v == anno.thickness)
        .map(|(_, l)| *l)
        .unwrap_or(thick_custom.as_str());
    ctx.dropdown_row(
        ry,
        "默认画笔与图形线宽",
        thick_label,
        DropdownId::AnnoThickness,
        true,
    );
    ry += pt.row_h;

    let tsize_custom = format!("{} px（自定义）", anno.text_size);
    let tsize_label = ANNO_TEXT_SIZE_OPTIONS
        .iter()
        .find(|(v, _)| *v == anno.text_size)
        .map(|(_, l)| *l)
        .unwrap_or(tsize_custom.as_str());
    ctx.dropdown_row(
        ry,
        "默认文本标注字号",
        tsize_label,
        DropdownId::AnnoTextSize,
        true,
    );
    ry += pt.row_h;

    let cr_custom = format!("{} px（自定义）", anno.shape_corner_radius);
    let cr_label = ANNO_CORNER_RADIUS_OPTIONS
        .iter()
        .find(|(v, _)| *v == anno.shape_corner_radius)
        .map(|(_, l)| *l)
        .unwrap_or(cr_custom.as_str());
    ctx.dropdown_row(
        ry,
        "矩形默认圆角半径",
        cr_label,
        DropdownId::AnnoCornerRadius,
        true,
    );
    ry += pt.row_h;

    ctx.checkbox_row(
        ry,
        "文本标注默认开启抗锯齿平滑描边（提升复杂背景可读性）",
        false,
        anno.text_outline,
        ControlId::CheckTextOutline,
        false,
    );
    cy += card1_h + (24.0 * s).round() as i32;

    // 卡片 2：斜铺水印默认设置
    ctx.draw_section_title(cy, "平铺水印默认样式");
    cy += (42.0 * s).round() as i32;

    let card2_h = pt.card_pad_y * 2 + pt.row_h * 4;
    draw_panel_card(
        ctx.surface,
        PhysicalRect::new(ctx.content_x, cy, ctx.content_w as u32, card2_h as u32),
        pt,
    );
    let mut ry2 = cy + pt.card_pad_y;

    ctx.input_row(
        ry2,
        "默认水印文案",
        &anno.watermark_text,
        "输入默认水印文字（如：仅供内部使用）",
        false,
        InputId::WatermarkText,
        InputAccessory::None,
        true,
    );
    ry2 += pt.row_h;

    let ang_custom = format!("{}°", anno.watermark_angle);
    let ang_label = WATERMARK_ANGLE_OPTIONS
        .iter()
        .find(|(v, _)| *v == anno.watermark_angle)
        .map(|(_, l)| *l)
        .unwrap_or(ang_custom.as_str());
    ctx.dropdown_row(
        ry2,
        "水印倾斜角度",
        ang_label,
        DropdownId::WatermarkAngle,
        true,
    );
    ry2 += pt.row_h;

    let op_custom = format!("{}%", anno.watermark_opacity);
    let op_label = WATERMARK_OPACITY_OPTIONS
        .iter()
        .find(|(v, _)| *v == anno.watermark_opacity)
        .map(|(_, l)| *l)
        .unwrap_or(op_custom.as_str());
    ctx.dropdown_row(
        ry2,
        "水印不透明度",
        op_label,
        DropdownId::WatermarkOpacity,
        true,
    );
    ry2 += pt.row_h;

    let rst_w = (144.0 * s).round() as i32;
    let rst_rc = PhysicalRect::new(
        ix,
        ry2 + (pt.row_h - pt.btn_h) / 2,
        rst_w as u32,
        pt.btn_h as u32,
    );
    draw_modern_button(
        ctx.surface,
        rst_rc,
        "重置标注偏好",
        ButtonStyle {
            variant: ButtonVariant::Secondary,
            hovered: ctx.hovered == Some(ControlId::ResetAnnotationPrefs),
            disabled: *anno == AnnotationPrefs::default(),
        },
        pt,
        ctx.texts,
    );
    ctx.hits.push(HitItem {
        id: ControlId::ResetAnnotationPrefs,
        rect: rst_rc,
    });
    ctx.texts.push(TextRun {
        x: rst_rc.right() + (14.0 * s).round() as i32,
        y: ry2,
        width: (ctx.content_x + ctx.content_w
            - pt.card_pad_x
            - rst_rc.right()
            - (16.0 * s).round() as i32)
            .max(100),
        height: pt.row_h,
        text: "仅还原标注参数与快捷色板，保留 OCR、保存目录和快捷键设置".into(),
        style: TextStyle::UiCaption,
        align: TextAlign::LeftEllipsis,
        color: TEXT_HINT,
    });
    cy + card2_h
}

fn render_save_tab(ctx: &mut PageCtx<'_, '_>, view: &TabView<'_>, cy: i32) -> i32 {
    let pt = ctx.pt;
    let s = ctx.scale();
    let cfg = view.config;
    let ix = ctx.inner_x();

    let card1_h = pt.card_pad_y * 2 + pt.row_h * 4 + (12.0 * s).round() as i32;
    draw_panel_card(
        ctx.surface,
        PhysicalRect::new(ctx.content_x, cy, ctx.content_w as u32, card1_h as u32),
        pt,
    );
    let mut ry = cy + pt.card_pad_y;

    ctx.checkbox_row(
        ry,
        "截图复制或贴图时自动保存 PNG 到下方目录",
        true,
        cfg.auto_save,
        ControlId::CheckAutoSave,
        true,
    );
    ry += pt.row_h;

    let lbl_w = (128.0 * s).round() as i32;
    let browse_w = (72.0 * s).round() as i32;
    let open_w = (72.0 * s).round() as i32;
    let gap = (8.0 * s).round() as i32;
    let dir_w = (ctx.inner_w() - lbl_w - browse_w - open_w - gap * 2).max(110);
    ctx.texts.push(TextRun {
        x: ix,
        y: ry,
        width: lbl_w,
        height: pt.row_h,
        text: "默认保存目录".into(),
        style: TextStyle::UiBody,
        align: TextAlign::Left,
        color: TOOLBAR_ICON,
    });
    let dir_rect = PhysicalRect::new(
        ix + lbl_w,
        ry + (pt.row_h - pt.dropdown_h) / 2,
        dir_w as u32,
        pt.dropdown_h as u32,
    );
    draw_modern_input(
        ctx.surface,
        dir_rect,
        &cfg.save_dir,
        ctx.focused_input == Some(InputId::SaveDir),
        ctx.hovered == Some(ControlId::Input(InputId::SaveDir)),
        pt,
        ctx.texts,
    );
    ctx.hits.push(HitItem {
        id: ControlId::Input(InputId::SaveDir),
        rect: dir_rect,
    });
    let browse_rect = PhysicalRect::new(
        dir_rect.right() + gap,
        dir_rect.y,
        browse_w as u32,
        pt.dropdown_h as u32,
    );
    draw_modern_button(
        ctx.surface,
        browse_rect,
        "浏览...",
        ButtonStyle {
            variant: ButtonVariant::Secondary,
            hovered: ctx.hovered == Some(ControlId::BrowseFolder(InputId::SaveDir)),
            disabled: false,
        },
        pt,
        ctx.texts,
    );
    ctx.hits.push(HitItem {
        id: ControlId::BrowseFolder(InputId::SaveDir),
        rect: browse_rect,
    });
    let open_rect = PhysicalRect::new(
        browse_rect.right() + gap,
        dir_rect.y,
        open_w as u32,
        pt.dropdown_h as u32,
    );
    draw_modern_button(
        ctx.surface,
        open_rect,
        "打开",
        ButtonStyle {
            variant: ButtonVariant::Primary,
            hovered: ctx.hovered == Some(ControlId::OpenSaveDir),
            disabled: false,
        },
        pt,
        ctx.texts,
    );
    ctx.hits.push(HitItem {
        id: ControlId::OpenSaveDir,
        rect: open_rect,
    });
    ctx.draw_row_divider(ry, pt.row_h);
    ry += pt.row_h;

    let fmt_label = SAVE_NAME_FORMAT_OPTIONS
        .iter()
        .find(|(k, _)| *k == cfg.save_name_format)
        .map(|(_, l)| *l)
        .unwrap_or("日期时间（2026-12-12_01-32-00）");
    ctx.dropdown_row(
        ry,
        "文件命名格式",
        fmt_label,
        DropdownId::SaveNameFormat,
        true,
    );
    ry += pt.row_h;

    ctx.texts.push(TextRun {
        x: ix,
        y: ry,
        width: lbl_w,
        height: pt.row_h,
        text: "文件名前缀".into(),
        style: TextStyle::UiBody,
        align: TextAlign::Left,
        color: TOOLBAR_ICON,
    });
    let prefix_w = (180.0 * s).round() as i32;
    let prefix_rect = PhysicalRect::new(
        ix + lbl_w,
        ry + (pt.row_h - pt.dropdown_h) / 2,
        prefix_w as u32,
        pt.dropdown_h as u32,
    );
    draw_modern_input(
        ctx.surface,
        prefix_rect,
        &cfg.file_prefix,
        ctx.focused_input == Some(InputId::FilePrefix),
        ctx.hovered == Some(ControlId::Input(InputId::FilePrefix)),
        pt,
        ctx.texts,
    );
    ctx.hits.push(HitItem {
        id: ControlId::Input(InputId::FilePrefix),
        rect: prefix_rect,
    });
    let sample_name = if cfg.save_name_format == "timestamp" {
        format!("{}_1733900000.png", cfg.file_prefix)
    } else {
        format!("{}_2026-12-12_01-32-00.png", cfg.file_prefix)
    };
    ctx.texts.push(TextRun {
        x: prefix_rect.right() + gap,
        y: ry,
        width: (ctx.content_x + ctx.content_w - pt.card_pad_x - prefix_rect.right() - gap).max(80),
        height: pt.row_h,
        text: format!("示例：{sample_name}"),
        style: TextStyle::UiCaption,
        align: TextAlign::LeftEllipsis,
        color: TEXT_HINT,
    });
    cy + card1_h
}

fn render_ocr_tab(ctx: &mut PageCtx<'_, '_>, view: &TabView<'_>, mut cy: i32) -> i32 {
    let pt = ctx.pt;
    let s = ctx.scale();
    let cfg = view.config;
    let ix = ctx.inner_x();

    // 卡片 1：默认 OCR 引擎与实时就绪状态
    let card1_h = pt.card_pad_y * 2 + pt.row_h * 3;
    draw_panel_card(
        ctx.surface,
        PhysicalRect::new(ctx.content_x, cy, ctx.content_w as u32, card1_h as u32),
        pt,
    );
    let mut ry = cy + pt.card_pad_y;

    let ocr_label = OCR_OPTIONS
        .iter()
        .find(|(k, _)| *k == cfg.ocr_engine)
        .map(|(_, l)| *l)
        .unwrap_or("本地 OCR（默认）");
    ctx.dropdown_row(
        ry,
        "默认文字识别引擎",
        ocr_label,
        DropdownId::OcrEngine,
        true,
    );
    ry += pt.row_h;

    ctx.checkbox_row(
        ry,
        "首选引擎未配置或不可用时，自动回退至 Windows 原生 OCR",
        false,
        cfg.ocr_fallback_windows,
        ControlId::CheckOcrFallback,
        true,
    );
    ry += pt.row_h;

    let ocr_cfg = cfg.to_ocr_config();
    let engine_ready = create_engine(&ocr_cfg).is_available();
    let is_native_direct = cfg.ocr_engine == "local"
        && cfg.local_ocr_bridge.trim().is_empty()
        && rustpin_ocr::LocalOcrEngine::new(ocr_cfg.local.clone())
            .native_launch_spec()
            .is_some();
    let left_w = (180.0 * s).round() as i32;
    ctx.texts.push(TextRun {
        x: ix,
        y: ry,
        width: left_w,
        height: pt.row_h,
        text: "当前引擎状态".into(),
        style: TextStyle::UiBody,
        align: TextAlign::Left,
        color: TOOLBAR_ICON,
    });
    let pill_text = if is_native_direct {
        "● 已就绪（内置直连模式）"
    } else if engine_ready {
        "● 已就绪（将直接调用此引擎）"
    } else if cfg.ocr_fallback_windows {
        "○ 待配置（当前会回退 Windows OCR）"
    } else {
        "○ 待配置（请填写下方参数）"
    };
    let pill_w = (268.0 * s).round() as i32;
    let pill_h = (28.0 * s).round() as i32;
    let pill_rc = PhysicalRect::new(
        ix + left_w,
        ry + (pt.row_h - pill_h) / 2,
        pill_w as u32,
        pill_h as u32,
    );
    ctx.surface.fill_rounded_rect(
        pill_rc,
        pill_h as f32 * 0.5,
        if engine_ready {
            SUCCESS_SOFT
        } else {
            TOOLBAR_HOVER
        },
    );
    ctx.texts.push(TextRun {
        x: pill_rc.x,
        y: pill_rc.y,
        width: pill_w,
        height: pill_h,
        text: pill_text.into(),
        style: TextStyle::UiCaption,
        align: TextAlign::Center,
        color: if engine_ready {
            SUCCESS_TEXT
        } else {
            TEXT_HINT
        },
    });
    cy += card1_h + (22.0 * s).round() as i32;

    // 卡片 2：当前引擎专属参数配置
    ctx.draw_section_title(cy, "引擎参数配置");
    cy += (40.0 * s).round() as i32;

    match cfg.ocr_engine.as_str() {
        "local" => {
            let c2_h = pt.card_pad_y * 2 + pt.row_h * 4;
            draw_panel_card(
                ctx.surface,
                PhysicalRect::new(ctx.content_x, cy, ctx.content_w as u32, c2_h as u32),
                pt,
            );
            let mut r2 = cy + pt.card_pad_y;

            let det_w = (156.0 * s).round() as i32;
            let det_rc = PhysicalRect::new(
                ix,
                r2 + (pt.row_h - pt.btn_h) / 2,
                det_w as u32,
                pt.btn_h as u32,
            );
            draw_modern_button(
                ctx.surface,
                det_rc,
                "自动检测本地路径",
                ButtonStyle {
                    variant: ButtonVariant::Primary,
                    hovered: ctx.hovered == Some(ControlId::AutoDetectLocalOcr),
                    disabled: false,
                },
                pt,
                ctx.texts,
            );
            ctx.hits.push(HitItem {
                id: ControlId::AutoDetectLocalOcr,
                rect: det_rc,
            });
            ctx.texts.push(TextRun {
                x: det_rc.right() + (14.0 * s).round() as i32,
                y: r2,
                width: (ctx.content_x + ctx.content_w
                    - pt.card_pad_x
                    - det_rc.right()
                    - (16.0 * s).round() as i32)
                    .max(100),
                height: pt.row_h,
                text: "自动扫描本机 OCR 组件、运行库目录与同目录桥接程序".into(),
                style: TextStyle::UiCaption,
                align: TextAlign::LeftEllipsis,
                color: TEXT_HINT,
            });
            ctx.draw_row_divider(r2, pt.row_h);
            r2 += pt.row_h;

            ctx.input_row(
                r2,
                "桥接程序路径",
                &cfg.local_ocr_bridge,
                "可选：外部 OCR 桥接 .exe（点击浏览或粘贴）",
                false,
                InputId::LocalOcrBridge,
                InputAccessory::Browse(ControlId::BrowseFile(InputId::LocalOcrBridge)),
                true,
            );
            r2 += pt.row_h;
            ctx.input_row(
                r2,
                "OCR 组件路径",
                &cfg.local_ocr_exe,
                "必填其一：本地 OCR 可执行文件完整路径",
                false,
                InputId::LocalOcrExe,
                InputAccessory::Browse(ControlId::BrowseFile(InputId::LocalOcrExe)),
                true,
            );
            r2 += pt.row_h;
            ctx.input_row(
                r2,
                "运行库目录",
                &cfg.local_ocr_dir,
                "可选：本地客户端 DLL 运行目录",
                false,
                InputId::LocalOcrDir,
                InputAccessory::Browse(ControlId::BrowseFolder(InputId::LocalOcrDir)),
                false,
            );
            cy + c2_h
        }
        "pp_ocr" => {
            let c2_h = pt.card_pad_y * 2 + pt.row_h * 2;
            draw_panel_card(
                ctx.surface,
                PhysicalRect::new(ctx.content_x, cy, ctx.content_w as u32, c2_h as u32),
                pt,
            );
            let mut r2 = cy + pt.card_pad_y;
            ctx.input_row(
                r2,
                "推理子进程路径",
                &cfg.pp_ocr_worker,
                "指向 PP-OCR 推理 CLI .exe（点击浏览或粘贴）",
                false,
                InputId::PpOcrWorker,
                InputAccessory::Browse(ControlId::BrowseFile(InputId::PpOcrWorker)),
                true,
            );
            r2 += pt.row_h;
            ctx.input_row(
                r2,
                "模型目录路径",
                &cfg.pp_ocr_models,
                "包含 det / rec / dict 模型文件的目录",
                false,
                InputId::PpOcrModels,
                InputAccessory::Browse(ControlId::BrowseFolder(InputId::PpOcrModels)),
                false,
            );
            cy + c2_h
        }
        "ai" => {
            let c2_h = pt.card_pad_y * 2 + pt.row_h * 5;
            draw_panel_card(
                ctx.surface,
                PhysicalRect::new(ctx.content_x, cy, ctx.content_w as u32, c2_h as u32),
                pt,
            );
            let mut r2 = cy + pt.card_pad_y;

            let proto_label = AI_PROTOCOL_OPTIONS
                .iter()
                .find(|(k, _)| *k == cfg.ai_ocr_protocol)
                .map(|(_, l)| *l)
                .unwrap_or("OpenAI 兼容协议（/chat/completions）");
            ctx.dropdown_row(r2, "接口协议", proto_label, DropdownId::AiProtocol, true);
            r2 += pt.row_h;

            let (ep_hint, model_hint, key_hint) = match cfg.ai_ocr_protocol.as_str() {
                "ollama" => (
                    "例如 http://127.0.0.1:11434（支持填基础地址或 /api/chat）",
                    "填写本机视觉模型名称（如 qwen2.5vl / llava）",
                    "本地 Ollama 通常可留空",
                ),
                "anthropic" => (
                    "填写兼容 Anthropic Messages 协议的地址（如 .../v1/messages）",
                    "填写支持视觉输入的模型名称",
                    "点击输入或粘贴 API Key（右侧小眼睛可切换明文）",
                ),
                _ => (
                    "填写 OpenAI 兼容地址（支持填 /v1 或 /v1/chat/completions）",
                    "填写支持视觉输入的模型名称",
                    "点击输入或粘贴 API Key（本地接口可留空）",
                ),
            };

            ctx.input_row(
                r2,
                "API Endpoint",
                &cfg.ai_ocr_endpoint,
                ep_hint,
                false,
                InputId::AiOcrEndpoint,
                InputAccessory::None,
                true,
            );
            r2 += pt.row_h;
            ctx.input_row(
                r2,
                "视觉模型名称",
                &cfg.ai_ocr_model,
                model_hint,
                false,
                InputId::AiOcrModel,
                InputAccessory::None,
                true,
            );
            r2 += pt.row_h;
            ctx.input_row(
                r2,
                "API Key",
                &cfg.ai_ocr_api_key,
                key_hint,
                !view.show_ai_api_key,
                InputId::AiOcrApiKey,
                InputAccessory::EyeToggle {
                    visible: view.show_ai_api_key,
                    id: ControlId::ToggleAiKeyVisibility,
                },
                true,
            );
            r2 += pt.row_h;

            let test_w = (128.0 * s).round() as i32;
            let test_rc = PhysicalRect::new(
                ix,
                r2 + (pt.row_h - pt.btn_h) / 2,
                test_w as u32,
                pt.btn_h as u32,
            );
            let test_label = if view.ai_testing {
                "正在测试..."
            } else {
                "测试 AI 连接"
            };
            draw_modern_button(
                ctx.surface,
                test_rc,
                test_label,
                ButtonStyle {
                    variant: ButtonVariant::Primary,
                    hovered: ctx.hovered == Some(ControlId::TestAiOcr),
                    disabled: view.ai_testing || !engine_ready,
                },
                pt,
                ctx.texts,
            );
            ctx.hits.push(HitItem {
                id: ControlId::TestAiOcr,
                rect: test_rc,
            });
            let (hint_text, hint_color) = if view.ai_testing {
                ("正在向 AI 接口发送握手测试...".to_string(), TEXT_HINT)
            } else if let Some((ok, msg)) = view.ai_test_status {
                (msg.clone(), if *ok { SUCCESS_TEXT } else { DANGER })
            } else {
                (
                    "支持手动填写任意兼容地址，同时用于截图识别与翻译".to_string(),
                    TEXT_HINT,
                )
            };
            ctx.texts.push(TextRun {
                x: test_rc.right() + (14.0 * s).round() as i32,
                y: r2,
                width: (ctx.content_x + ctx.content_w
                    - pt.card_pad_x
                    - test_rc.right()
                    - (16.0 * s).round() as i32)
                    .max(100),
                height: pt.row_h,
                text: hint_text,
                style: TextStyle::UiCaption,
                align: TextAlign::LeftEllipsis,
                color: hint_color,
            });
            cy + c2_h
        }
        _ => {
            let c2_h = pt.card_pad_y * 2 + pt.row_h;
            draw_panel_card(
                ctx.surface,
                PhysicalRect::new(ctx.content_x, cy, ctx.content_w as u32, c2_h as u32),
                pt,
            );
            ctx.info_row(
                cy + pt.card_pad_y,
                "零配置开箱即用",
                "直接调用 Windows 10/11 系统内置离线语言包，无需额外依赖",
                false,
            );
            cy + c2_h
        }
    }
}

fn render_shortcuts_tab(ctx: &mut PageCtx<'_, '_>, view: &TabView<'_>, mut cy: i32) -> i32 {
    let pt = ctx.pt;
    let s = ctx.scale();
    let cfg = view.config;
    let ix = ctx.inner_x();

    // 1. 全局快捷键自定义录制卡片
    ctx.texts.push(TextRun {
        x: ctx.content_x,
        y: cy,
        width: ctx.content_w,
        height: (28.0 * s).round() as i32,
        text: "全局快捷键（点击按键框录制，支持 F1~F12 或 Ctrl / Alt / Shift 组合）".into(),
        style: TextStyle::UiBodySemibold,
        align: TextAlign::Left,
        color: TOOLBAR_ICON,
    });
    cy += (34.0 * s).round() as i32;

    enum ShortcutRowKind {
        Hotkey {
            target: HotkeyTarget,
            label: String,
            display: String,
            action_id: ControlId,
            action_label: &'static str,
            action_enabled: bool,
        },
        AddExtra,
    }

    let mut hk_rows = Vec::with_capacity(4 + cfg.hotkey_capture_extra.len());
    hk_rows.push(ShortcutRowKind::Hotkey {
        target: HotkeyTarget::Capture,
        label: "全局唤起截图（主）".into(),
        display: if cfg.hotkey_capture.is_empty() {
            format!("默认 ({})", view.active_hotkeys.capture)
        } else {
            view.active_hotkeys.capture.clone()
        },
        action_id: ControlId::ResetHotkey(HotkeyTarget::Capture),
        action_label: "默认",
        action_enabled: !cfg.hotkey_capture.is_empty(),
    });
    for (i, spec) in cfg.hotkey_capture_extra.iter().enumerate() {
        let display = match view.active_hotkeys.capture_extra.get(i) {
            Some(Some(bound)) => bound.clone(),
            _ => format!("{spec} (被占用)"),
        };
        hk_rows.push(ShortcutRowKind::Hotkey {
            target: HotkeyTarget::CaptureExtra(i),
            label: format!("附加截图快捷键 {}", i + 1),
            display,
            action_id: ControlId::RemoveCaptureHotkey(i),
            action_label: "删除",
            action_enabled: true,
        });
    }
    if cfg.hotkey_capture_extra.len() < MAX_EXTRA_CAPTURE_HOTKEYS
        || view.recording_hotkey == Some(HotkeyTarget::NewCaptureExtra)
    {
        hk_rows.push(ShortcutRowKind::AddExtra);
    }
    hk_rows.push(ShortcutRowKind::Hotkey {
        target: HotkeyTarget::Pin,
        label: "剪贴板一键贴图".into(),
        display: if cfg.hotkey_pin.is_empty() {
            format!(
                "默认 ({})",
                view.active_hotkeys.pin.as_deref().unwrap_or("未绑定")
            )
        } else {
            view.active_hotkeys
                .pin
                .clone()
                .unwrap_or_else(|| cfg.hotkey_pin.clone())
        },
        action_id: ControlId::ResetHotkey(HotkeyTarget::Pin),
        action_label: "默认",
        action_enabled: !cfg.hotkey_pin.is_empty(),
    });
    hk_rows.push(ShortcutRowKind::Hotkey {
        target: HotkeyTarget::TogglePins,
        label: "隐藏 / 显示全部贴图".into(),
        display: if cfg.hotkey_toggle_pins.is_empty() {
            format!(
                "默认 ({})",
                view.active_hotkeys
                    .toggle_pins
                    .as_deref()
                    .unwrap_or("未绑定")
            )
        } else {
            view.active_hotkeys
                .toggle_pins
                .clone()
                .unwrap_or_else(|| cfg.hotkey_toggle_pins.clone())
        },
        action_id: ControlId::ResetHotkey(HotkeyTarget::TogglePins),
        action_label: "默认",
        action_enabled: !cfg.hotkey_toggle_pins.is_empty(),
    });

    let hk_card_h = pt.card_pad_y * 2 + pt.row_h * hk_rows.len() as i32;
    draw_panel_card(
        ctx.surface,
        PhysicalRect::new(ctx.content_x, cy, ctx.content_w as u32, hk_card_h as u32),
        pt,
    );
    let mut hky = cy + pt.card_pad_y;
    let reset_w = (68.0 * s).round() as i32;
    let rec_w = (210.0 * s).round() as i32;
    let gap = (10.0 * s).round() as i32;

    for (idx, row) in hk_rows.iter().enumerate() {
        let reset_rc = PhysicalRect::new(
            ctx.content_x + ctx.content_w - pt.card_pad_x - reset_w,
            hky + (pt.row_h - pt.btn_h) / 2,
            reset_w as u32,
            pt.btn_h as u32,
        );
        let rec_rc = PhysicalRect::new(
            reset_rc.x - gap - rec_w,
            reset_rc.y,
            rec_w as u32,
            pt.btn_h as u32,
        );
        match row {
            ShortcutRowKind::Hotkey {
                target,
                label,
                display,
                action_id,
                action_label,
                action_enabled,
            } => {
                ctx.texts.push(TextRun {
                    x: ix,
                    y: hky,
                    width: (rec_rc.x - ix - gap).max(100),
                    height: pt.row_h,
                    text: label.clone(),
                    style: TextStyle::UiBody,
                    align: TextAlign::Left,
                    color: TOOLBAR_ICON,
                });

                let is_recording = view.recording_hotkey == Some(*target);
                let rec_text = if is_recording {
                    "请按下新快捷键 (Esc 取消)"
                } else {
                    display.as_str()
                };
                draw_modern_button(
                    ctx.surface,
                    rec_rc,
                    rec_text,
                    ButtonStyle {
                        variant: if is_recording {
                            ButtonVariant::Primary
                        } else {
                            ButtonVariant::Secondary
                        },
                        hovered: ctx.hovered == Some(ControlId::RecordHotkey(*target)),
                        disabled: false,
                    },
                    pt,
                    ctx.texts,
                );
                ctx.hits.push(HitItem {
                    id: ControlId::RecordHotkey(*target),
                    rect: rec_rc,
                });

                draw_modern_button(
                    ctx.surface,
                    reset_rc,
                    action_label,
                    ButtonStyle {
                        variant: ButtonVariant::Secondary,
                        hovered: ctx.hovered == Some(*action_id),
                        disabled: !*action_enabled,
                    },
                    pt,
                    ctx.texts,
                );
                if *action_enabled {
                    ctx.hits.push(HitItem {
                        id: *action_id,
                        rect: reset_rc,
                    });
                }
            }
            ShortcutRowKind::AddExtra => {
                ctx.texts.push(TextRun {
                    x: ix,
                    y: hky,
                    width: (rec_rc.x - ix - gap).max(100),
                    height: pt.row_h,
                    text: format!(
                        "添加自定义截图快捷键（最多 {} 个附加）",
                        MAX_EXTRA_CAPTURE_HOTKEYS
                    ),
                    style: TextStyle::UiCaption,
                    align: TextAlign::Left,
                    color: TEXT_HINT,
                });
                let is_recording = view.recording_hotkey == Some(HotkeyTarget::NewCaptureExtra);
                let add_label = if is_recording {
                    "请按下新快捷键 (Esc 取消)"
                } else {
                    "+ 添加截图快捷键"
                };
                let add_rc = PhysicalRect::new(
                    rec_rc.x,
                    rec_rc.y,
                    (reset_rc.right() - rec_rc.x) as u32,
                    pt.btn_h as u32,
                );
                draw_modern_button(
                    ctx.surface,
                    add_rc,
                    add_label,
                    ButtonStyle {
                        variant: if is_recording {
                            ButtonVariant::Primary
                        } else {
                            ButtonVariant::Secondary
                        },
                        hovered: ctx.hovered == Some(ControlId::AddCaptureHotkey),
                        disabled: false,
                    },
                    pt,
                    ctx.texts,
                );
                ctx.hits.push(HitItem {
                    id: ControlId::AddCaptureHotkey,
                    rect: add_rc,
                });
            }
        }

        if idx + 1 < hk_rows.len() {
            ctx.draw_row_divider(hky, pt.row_h);
        }
        hky += pt.row_h;
    }
    cy += hk_card_h + (22.0 * s).round() as i32;

    // 2. 最新全量内置快捷键参考表（含折线/箭头/文本/水印/像素标尺）
    ctx.texts.push(TextRun {
        x: ctx.content_x,
        y: cy,
        width: ctx.content_w,
        height: (28.0 * s).round() as i32,
        text: "截图蒙层、矢量标注与贴图内置快捷键".into(),
        style: TextStyle::UiBodySemibold,
        align: TextAlign::Left,
        color: TOOLBAR_ICON,
    });
    cy += (34.0 * s).round() as i32;

    let items: [(&str, &str); 14] = [
        (
            "W / A / S / D",
            "逐像素（1px）微调鼠标光标位置，精准对齐与取色",
        ),
        (
            "鼠标滚轮",
            "未框选时切换父/子 UI 吸附；标注时调粗细/圆角/不透明度",
        ),
        ("Tab", "切换「窗口内 UI 元素」与「仅顶层窗口」吸附模式"),
        (
            "方向键",
            "1px 移动选区（Shift 调大小 / Ctrl 10px 快速步进）",
        ),
        ("M", "开关屏幕像素标尺与全屏十字测距参考线"),
        (
            "Shift+2 / 3",
            "快速切换「折线」（支持连续点选与 45° 吸附）/「箭头」",
        ),
        ("Shift+8 / -", "快速切换「文本标注」/「斜铺防截屏水印」工具"),
        (
            "Ctrl+Z / Y",
            "撤销或重做矢量标注（点击已选色块可弹出自定义调色板）",
        ),
        ("R / Shift+R", "恢复上次截图选区 / 立即重复复制上次选区"),
        (", / .", "打开截图历史中心查看并复用历史截图"),
        (
            "Shift / C",
            "切换 HEX / RGB 色值格式 / 复制色值（记录最近 10 个）",
        ),
        ("L / G", "对选区或悬停区域启动长截图 / 区域 MP4·GIF 录屏"),
        (
            "T / E / F2",
            "OCR 识别翻译 / 贴图二次标注 / 将选区贴图到桌面",
        ),
        (
            "Ctrl+S / Enter",
            "保存为 PNG / 复制到剪贴板（Esc 或右键退出）",
        ),
    ];
    let row_h = (42.0 * s).round() as i32;
    let card_h = pt.card_pad_y * 2 + row_h * items.len() as i32;
    draw_panel_card(
        ctx.surface,
        PhysicalRect::new(ctx.content_x, cy, ctx.content_w as u32, card_h as u32),
        pt,
    );
    let mut ry = cy + pt.card_pad_y;
    let key_w = (146.0 * s).round() as i32;
    let pill_h = (28.0 * s).round() as i32;
    for (idx, &(k, d)) in items.iter().enumerate() {
        let pill = PhysicalRect::new(ix, ry + (row_h - pill_h) / 2, key_w as u32, pill_h as u32);
        ctx.surface.fill_rounded_rect(pill, 6.0 * s, TOOLTIP_KEY_BG);
        ctx.texts.push(TextRun {
            x: pill.x,
            y: pill.y,
            width: key_w,
            height: pill_h,
            text: k.into(),
            style: TextStyle::UiSemibold,
            align: TextAlign::Center,
            color: TOOLBAR_ICON,
        });
        ctx.texts.push(TextRun {
            x: pill.right() + (16.0 * s).round() as i32,
            y: ry,
            width: (ctx.inner_w() - key_w - (16.0 * s).round() as i32).max(100),
            height: row_h,
            text: d.into(),
            style: TextStyle::UiBody,
            align: TextAlign::LeftEllipsis,
            color: TOOLBAR_ICON,
        });
        if idx + 1 < items.len() {
            ctx.surface
                .fill_rect(ix, ry + row_h - 1, ctx.inner_w(), 1, PANEL_DIVIDER);
        }
        ry += row_h;
    }
    cy + card_h
}

fn render_about_tab(ctx: &mut PageCtx<'_, '_>, view: &TabView<'_>, cy: i32) -> i32 {
    let pt = ctx.pt;
    let s = ctx.scale();
    let ix = ctx.inner_x();

    let card_h = pt.card_pad_y * 2 + pt.row_h * 7;
    draw_panel_card(
        ctx.surface,
        PhysicalRect::new(ctx.content_x, cy, ctx.content_w as u32, card_h as u32),
        pt,
    );
    let mut ry = cy + pt.card_pad_y;
    let ver_text = match view.update_available {
        Some(latest) => {
            format!("RustPin v{CURRENT_VERSION}（可更新至 {latest} · MIT 开源协议）")
        }
        None => format!("RustPin v{CURRENT_VERSION}（单文件绿色便携版 · MIT 开源协议）"),
    };
    ctx.info_row(ry, "软件版本", &ver_text, true);
    ry += pt.row_h;
    ctx.info_row(
        ry,
        "核心特性",
        "多屏混合 DPI · 矢量标注与调色板 · 贴图 · 多引擎 OCR · 长截图 · MP4/GIF 录屏",
        true,
    );
    ry += pt.row_h;
    ctx.info_row(
        ry,
        "配置文件",
        &AppConfig::config_path().to_string_lossy(),
        true,
    );
    ry += pt.row_h;

    ctx.dropdown_row(
        ry,
        "检测更新源",
        UPDATE_SOURCE_OPTIONS
            .iter()
            .find(|(key, _)| *key == view.config.update_source)
            .map(|(_, label)| *label)
            .unwrap_or(UPDATE_SOURCE_OPTIONS[0].1),
        DropdownId::UpdateSource,
        true,
    );
    ry += pt.row_h;

    ctx.checkbox_row(
        ry,
        "自动检查新版本并提醒（托盘提示、红点与弹窗）",
        false,
        view.config.auto_check_update,
        ControlId::CheckAutoCheckUpdate,
        true,
    );
    ry += pt.row_h;

    // 检查 / 一键自动更新行（单按钮：有新版直接开始下载更新，无需再点二次下载按钮）
    let upd_w = (128.0 * s).round() as i32;
    let upd_rc = PhysicalRect::new(
        ix,
        ry + (pt.row_h - pt.btn_h) / 2,
        upd_w as u32,
        pt.btn_h as u32,
    );
    let upd_label = if view.update_installing {
        "正在更新..."
    } else if view.update_checking {
        "正在检查..."
    } else if view.update_available.is_some() {
        "立即更新"
    } else {
        "检查更新"
    };
    draw_modern_button(
        ctx.surface,
        upd_rc,
        upd_label,
        ButtonStyle {
            variant: ButtonVariant::Primary,
            hovered: ctx.hovered == Some(ControlId::CheckUpdate),
            disabled: view.update_checking || view.update_installing,
        },
        pt,
        ctx.texts,
    );
    ctx.hits.push(HitItem {
        id: ControlId::CheckUpdate,
        rect: upd_rc,
    });

    let status_left = upd_rc.right() + (12.0 * s).round() as i32;
    let (upd_msg, upd_color) = if let Some((ok, msg, _)) = view.update_status {
        (msg.clone(), if *ok { SUCCESS_TEXT } else { DANGER })
    } else if view.update_installing {
        ("正在下载并校验安装包...".to_string(), TEXT_HINT)
    } else if view.update_checking {
        ("正在检查更新...".to_string(), TEXT_HINT)
    } else {
        (
            format!(
                "点击检查，发现新版本将通过 {} 自动下载并重启更新",
                if view.config.update_source == "github" {
                    "GitHub"
                } else {
                    "CNB 国内源"
                }
            ),
            TEXT_HINT,
        )
    };
    ctx.texts.push(TextRun {
        x: status_left,
        y: ry,
        width: (ctx.content_x + ctx.content_w - pt.card_pad_x - status_left).max(80),
        height: pt.row_h,
        text: upd_msg,
        style: TextStyle::UiCaption,
        align: TextAlign::LeftEllipsis,
        color: upd_color,
    });
    if view.update_installing {
        let bar_width = (ctx.content_x + ctx.content_w - pt.card_pad_x - status_left).max(24);
        let bar_y = ry + pt.row_h - (5.0 * s).round() as i32;
        let bar_h = (3.0 * s).round().max(2.0) as i32;
        ctx.surface.fill_rounded_rect(
            PhysicalRect::new(status_left, bar_y, bar_width as u32, bar_h as u32),
            bar_h as f32 / 2.0,
            PANEL_DIVIDER,
        );
        if let Some(progress) = view.download_progress {
            if let Some(total) = progress.total {
                let filled =
                    (bar_width as u64 * progress.received.min(total) / total.max(1)) as i32;
                if filled > 0 {
                    ctx.surface.fill_rounded_rect(
                        PhysicalRect::new(status_left, bar_y, filled as u32, bar_h as u32),
                        bar_h as f32 / 2.0,
                        ACCENT,
                    );
                }
            } else {
                let moving_width = (bar_width / 4).max(18);
                let travel = (bar_width - moving_width).max(1) as u64;
                let phase = progress.received / (64 * 1024) % (travel * 2);
                let moving_x = status_left + phase.min(travel).min(travel * 2 - phase) as i32;
                ctx.surface.fill_rounded_rect(
                    PhysicalRect::new(moving_x, bar_y, moving_width as u32, bar_h as u32),
                    bar_h as f32 / 2.0,
                    ACCENT,
                );
            }
        }
    }
    ctx.draw_row_divider(ry, pt.row_h);
    ry += pt.row_h;

    let btn_w = (144.0 * s).round() as i32;
    let btn_rect = PhysicalRect::new(
        ix,
        ry + (pt.row_h - pt.btn_h) / 2,
        btn_w as u32,
        pt.btn_h as u32,
    );
    draw_modern_button(
        ctx.surface,
        btn_rect,
        "打开数据目录",
        ButtonStyle {
            variant: ButtonVariant::Secondary,
            hovered: ctx.hovered == Some(ControlId::OpenConfigDir),
            disabled: false,
        },
        pt,
        ctx.texts,
    );
    ctx.hits.push(HitItem {
        id: ControlId::OpenConfigDir,
        rect: btn_rect,
    });
    cy + card_h
}
