//! 设置中心各分页内容绘制模块。
//!
//! 按侧边栏分页拆分为 9 个独立函数，仅保留必要且具备实际功能的设置项：
//! - 系统（开机自启、历史条数、数据目录预览与切换）；
//! - 截图与贴图（快捷键提示卡、元素吸附模式、贴图光晕外观/双击行为/默认置顶）；
//! - 标注（6 格自定义快捷色板、默认线宽/字号/圆角/文字描边、默认平铺水印样式与重置）；
//! - 保存（自动保存开关、默认保存目录预览/更改/打开、文件命名格式、前缀与示例）；
//! - 文字识别（引擎切换与就绪状态、本地自动检测、路径预览选择、AI 接口与连接测试）；
//! - 翻译（翻译方式与目标语言，AI 模型配置按所选方式动态展示）；
//! - 快捷键（全局热键录制与重置、内置快捷键参考表）；
//! - 配置迁移（独立菜单，仅提供导出配置与导入配置）；
//! - 关于（查看软件版本、检测更新源、自动/手动检查更新与导出诊断日志）。

use rustpin_core::PhysicalRect;
use rustpin_ocr::create_engine;
use rustpin_platform::MAX_EXTRA_CAPTURE_HOTKEYS;

use crate::canvas::COLOR_PALETTE;
use crate::config::{AnnotationPrefs, AppConfig};
use crate::floating_ui::{
    draw_modern_button, draw_modern_input, draw_panel_card, ButtonStyle, ButtonVariant,
};
use crate::icons::{draw_app_icon, draw_github_icon};
use crate::text::{measure_text_width, TextAlign, TextRun, TextStyle};
use crate::theme::{
    DANGER, PANEL_DIVIDER, SUCCESS_SOFT, SUCCESS_TEXT, TEXT_HINT, TOOLBAR_HOVER, TOOLBAR_ICON,
    TOOLTIP_KEY_BG, WHITE,
};
use crate::updater::CURRENT_VERSION;

use super::controls::{draw_mini_checkerboard, InputAccessory, PageCtx, PathAction, PathKind};
use super::{
    ActiveHotkeys, ControlId, DropdownId, HitItem, HotkeyTarget, InputId, PathField, SettingsTab,
    AI_PROTOCOL_OPTIONS, ANNO_CORNER_RADIUS_OPTIONS, ANNO_TEXT_SIZE_OPTIONS,
    ANNO_THICKNESS_OPTIONS, HISTORY_LIMIT_OPTIONS, OCR_OPTIONS, PIN_CARD_STYLE_OPTIONS,
    PIN_DBLCLK_OPTIONS, SAVE_NAME_FORMAT_OPTIONS, SNAP_MODE_OPTIONS, TRANSLATE_ENGINE_OPTIONS,
    TRANSLATE_FREE_PRIORITY_OPTIONS, TRANSLATE_LANG_OPTIONS, UPDATE_INTERVAL_OPTIONS,
    UPDATE_SOURCE_OPTIONS, WATERMARK_ANGLE_OPTIONS, WATERMARK_OPACITY_OPTIONS,
};

/// 供分页绘制只读访问的运行时状态视图（解耦对 `SettingsState` 内部可变字段的借用冲突）。
pub(super) struct TabView<'a> {
    pub config: &'a AppConfig,
    pub active_hotkeys: &'a ActiveHotkeys,
    pub recording_hotkey: Option<HotkeyTarget>,
    pub show_ai_api_key: bool,
    pub ai_testing: bool,
    pub ai_test_status: Option<&'a (bool, String)>,
    pub show_translate_api_key: bool,
    pub translate_testing: bool,
    pub translate_test_status: Option<&'a (bool, String)>,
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
        SettingsTab::Translate => render_translate_tab(ctx, view, start_y),
        SettingsTab::Shortcuts => render_shortcuts_tab(ctx, view, start_y),
        SettingsTab::ConfigMigration => render_config_migration_tab(ctx, start_y),
        SettingsTab::About => render_about_tab(ctx, view, start_y),
    }
}

fn render_system_tab(ctx: &mut PageCtx<'_, '_>, view: &TabView<'_>, cy: i32) -> i32 {
    let pt = ctx.pt;
    let cfg = view.config;
    let path_h = ctx.path_row_height();

    let card_h = pt.card_pad_y * 2 + pt.row_h * 3 + path_h;
    draw_panel_card(
        ctx.surface,
        PhysicalRect::new(ctx.content_x, cy, ctx.content_w as u32, card_h as u32),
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

    ctx.checkbox_row(
        ry,
        "启动时显示通知",
        true,
        cfg.notify_on_startup,
        ControlId::CheckStartupNotification,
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

    let is_custom_dir = AppConfig::is_custom_data_dir();
    let data_dir = AppConfig::app_data_dir().to_string_lossy().into_owned();
    let actions = [
        PathAction {
            label: "更改...",
            id: ControlId::BrowseDataDir,
            variant: ButtonVariant::Secondary,
            disabled: false,
            width_dp: 68.0,
        },
        PathAction {
            label: "打开",
            id: ControlId::OpenConfigDir,
            variant: ButtonVariant::Primary,
            disabled: false,
            width_dp: 58.0,
        },
        PathAction {
            label: "恢复默认",
            id: ControlId::ResetDataDir,
            variant: ButtonVariant::Secondary,
            disabled: !is_custom_dir,
            width_dp: 80.0,
        },
    ];
    ctx.path_preview_row(
        ry,
        "配置与数据目录",
        PathKind::Folder,
        &data_dir,
        "",
        &actions,
        false,
    );

    cy + card_h
}

fn render_capture_tab(ctx: &mut PageCtx<'_, '_>, view: &TabView<'_>, mut cy: i32) -> i32 {
    let pt = ctx.pt;
    let s = ctx.scale();
    let cfg = view.config;

    // 卡片 1：截图检测与引导
    let card1_h = pt.card_pad_y * 2 + pt.row_h * 2;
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
        false,
    );
    cy += card1_h + (24.0 * s).round() as i32;

    // 卡片 2：桌面贴图行为与光晕边框外观
    ctx.draw_section_title(cy, "桌面贴图");
    cy += (42.0 * s).round() as i32;

    let card2_h = pt.card_pad_y * 2 + pt.row_h * 3;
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
        .unwrap_or("主题色光晕（推荐）");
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
        "新建贴图时默认窗口置顶",
        false,
        cfg.pin_default_topmost,
        ControlId::CheckPinTopmost,
        false,
    );
    cy + card2_h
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
            .stroke_rounded_rect(sw_rc, 5.0 * s, 1.0, pt.border);
    }
    let rp_w = (112.0 * s).round() as i32;
    let rp_rc = PhysicalRect::new(
        ctx.content_x + ctx.content_w - pt.card_pad_x - rp_w,
        ry + (pt.row_h - pt.btn_h) / 2,
        rp_w as u32,
        pt.btn_h as u32,
    );
    let palette_is_default = anno.palette == COLOR_PALETTE;
    draw_modern_button(
        ctx.surface,
        rp_rc,
        "恢复默认色板",
        ButtonStyle {
            variant: ButtonVariant::Secondary,
            hovered: ctx.hovered == Some(ControlId::ResetPalette),
            disabled: palette_is_default,
        },
        pt,
        ctx.texts,
    );
    if !palette_is_default {
        ctx.hits.push(HitItem {
            id: ControlId::ResetPalette,
            rect: rp_rc,
        });
    }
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
        "文本标注默认开启抗锯齿平滑描边",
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

    ctx.action_row(
        ry2,
        "恢复标注默认参数",
        "重置标注偏好",
        124.0,
        ButtonVariant::Secondary,
        *anno == AnnotationPrefs::default(),
        ControlId::ResetAnnotationPrefs,
        false,
    );
    cy + card2_h
}

fn render_save_tab(ctx: &mut PageCtx<'_, '_>, view: &TabView<'_>, cy: i32) -> i32 {
    let pt = ctx.pt;
    let s = ctx.scale();
    let cfg = view.config;
    let ix = ctx.inner_x();
    let path_h = ctx.path_row_height();

    let card1_h = pt.card_pad_y * 2 + pt.row_h * 3 + path_h;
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

    let save_actions = [
        PathAction {
            label: "更改...",
            id: ControlId::BrowseFolder(PathField::SaveDir),
            variant: ButtonVariant::Secondary,
            disabled: false,
            width_dp: 68.0,
        },
        PathAction {
            label: "打开",
            id: ControlId::OpenSaveDir,
            variant: ButtonVariant::Primary,
            disabled: false,
            width_dp: 58.0,
        },
    ];
    ry += ctx.path_preview_row(
        ry,
        "默认保存目录",
        PathKind::Folder,
        &cfg.save_dir,
        "未设置",
        &save_actions,
        true,
    );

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

    let lbl_w = (128.0 * s).round() as i32;
    let gap = (8.0 * s).round() as i32;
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

fn ocr_path_actions(field: PathField, is_folder: bool, has_value: bool) -> Vec<PathAction> {
    let browse_id = if is_folder {
        ControlId::BrowseFolder(field)
    } else {
        ControlId::BrowseFile(field)
    };
    let mut actions = vec![PathAction {
        label: "选择...",
        id: browse_id,
        variant: ButtonVariant::Secondary,
        disabled: false,
        width_dp: 68.0,
    }];
    if has_value {
        actions.push(PathAction {
            label: "清除",
            id: ControlId::ClearPath(field),
            variant: ButtonVariant::Secondary,
            disabled: false,
            width_dp: 56.0,
        });
    }
    actions
}

/// 「翻译」分页：翻译方式与目标语言，AI 配置仅在需要时展示。
fn render_translate_tab(ctx: &mut PageCtx<'_, '_>, view: &TabView<'_>, mut cy: i32) -> i32 {
    let pt = ctx.pt;
    let s = ctx.scale();
    let cfg = view.config;

    // 卡片 1：翻译方式、目标语言与免 Key 渠道优先级
    let show_priority = cfg.translate_engine != "ai";
    let card1_rows = if show_priority { 3 } else { 2 };
    let card1_h = pt.card_pad_y * 2 + pt.row_h * card1_rows;
    draw_panel_card(
        ctx.surface,
        PhysicalRect::new(ctx.content_x, cy, ctx.content_w as u32, card1_h as u32),
        pt,
    );
    let mut ry = cy + pt.card_pad_y;

    let engine_label = TRANSLATE_ENGINE_OPTIONS
        .iter()
        .find(|(k, _)| *k == cfg.translate_engine)
        .map(|(_, l)| *l)
        .unwrap_or("自动（AI 已配置时优先）");
    ctx.dropdown_row(
        ry,
        "翻译方式",
        engine_label,
        DropdownId::TranslateEngine,
        true,
    );
    ry += pt.row_h;

    let lang_label = TRANSLATE_LANG_OPTIONS
        .iter()
        .find(|(k, _)| *k == cfg.translate_target_lang)
        .map(|(_, l)| *l)
        .unwrap_or("自动判断（中文 ↔ 英文）");
    ctx.dropdown_row(
        ry,
        "目标语言",
        lang_label,
        DropdownId::TranslateLang,
        show_priority,
    );
    ry += pt.row_h;

    if show_priority {
        let priority_label = TRANSLATE_FREE_PRIORITY_OPTIONS
            .iter()
            .find(|(k, _)| *k == cfg.translate_free_priority)
            .map(|(_, l)| *l)
            .unwrap_or("Bing（推荐）");
        ctx.dropdown_row(
            ry,
            "免 Key 渠道优先级",
            priority_label,
            DropdownId::TranslateFreePriority,
            false,
        );
    }
    cy += card1_h;

    if cfg.translate_engine == "free" {
        return cy;
    }

    // 卡片 2：AI 模型配置（自动模式下为可选，AI 模式下为必填）
    cy += (22.0 * s).round() as i32;
    let ai_required = cfg.translate_engine == "ai";
    ctx.draw_section_title(
        cy,
        if ai_required {
            "AI 模型配置（必填）"
        } else {
            "AI 模型配置（可选）"
        },
    );
    cy += (40.0 * s).round() as i32;

    let ai_card_h = pt.card_pad_y * 2 + pt.row_h * 5;
    draw_panel_card(
        ctx.surface,
        PhysicalRect::new(ctx.content_x, cy, ctx.content_w as u32, ai_card_h as u32),
        pt,
    );
    let mut ty = cy + pt.card_pad_y;
    let ix = ctx.inner_x();

    let proto_label = AI_PROTOCOL_OPTIONS
        .iter()
        .find(|(k, _)| *k == cfg.translate_protocol)
        .map(|(_, l)| *l)
        .unwrap_or("OpenAI 兼容协议（/chat/completions）");
    ctx.dropdown_row(
        ty,
        "AI 接口协议",
        proto_label,
        DropdownId::TranslateProtocol,
        true,
    );
    ty += pt.row_h;

    ctx.input_row(
        ty,
        "AI Endpoint",
        &cfg.translate_endpoint,
        "",
        false,
        InputId::TranslateEndpoint,
        InputAccessory::None,
        true,
    );
    ty += pt.row_h;
    ctx.input_row(
        ty,
        "AI 模型名称",
        &cfg.translate_model,
        "",
        false,
        InputId::TranslateModel,
        InputAccessory::None,
        true,
    );
    ty += pt.row_h;
    ctx.input_row(
        ty,
        "AI API Key",
        &cfg.translate_api_key,
        "",
        !view.show_translate_api_key,
        InputId::TranslateApiKey,
        InputAccessory::EyeToggle {
            visible: view.show_translate_api_key,
            id: ControlId::ToggleTranslateKeyVisibility,
        },
        true,
    );
    ty += pt.row_h;

    let trans_ai_cfg = rustpin_ocr::AiVisionOcrConfig {
        protocol: rustpin_ocr::AiApiProtocol::from_key(&cfg.translate_protocol),
        endpoint: cfg.translate_endpoint.trim().to_string(),
        api_key: cfg.translate_api_key.trim().to_string(),
        model: cfg.translate_model.trim().to_string(),
        ..rustpin_ocr::AiVisionOcrConfig::default()
    };
    let trans_ai_ready =
        rustpin_ocr::OcrEngine::is_available(&rustpin_ocr::AiVisionOcrEngine::new(trans_ai_cfg));
    let test_w = (132.0 * s).round() as i32;
    let test_rc = PhysicalRect::new(
        ctx.content_x + ctx.content_w - pt.card_pad_x - test_w,
        ty + (pt.row_h - pt.btn_h) / 2,
        test_w as u32,
        pt.btn_h as u32,
    );
    let test_disabled = view.translate_testing || !trans_ai_ready;
    let test_label = if view.translate_testing {
        "正在测试..."
    } else {
        "测试翻译连接"
    };
    let lbl_w = (88.0 * s).round() as i32;
    ctx.texts.push(TextRun {
        x: ix,
        y: ty,
        width: lbl_w,
        height: pt.row_h,
        text: "连接测试".into(),
        style: TextStyle::UiBody,
        align: TextAlign::Left,
        color: TOOLBAR_ICON,
    });
    if view.translate_testing {
        let status_x = ix + lbl_w + (8.0 * s).round() as i32;
        ctx.texts.push(TextRun {
            x: status_x,
            y: ty,
            width: (test_rc.x - status_x - (12.0 * s).round() as i32).max(60),
            height: pt.row_h,
            text: "正在发送握手测试...".into(),
            style: TextStyle::UiCaption,
            align: TextAlign::LeftEllipsis,
            color: TEXT_HINT,
        });
    } else if let Some((ok, msg)) = view.translate_test_status {
        let status_x = ix + lbl_w + (8.0 * s).round() as i32;
        ctx.texts.push(TextRun {
            x: status_x,
            y: ty,
            width: (test_rc.x - status_x - (12.0 * s).round() as i32).max(60),
            height: pt.row_h,
            text: msg.clone(),
            style: TextStyle::UiCaption,
            align: TextAlign::LeftEllipsis,
            color: if *ok { SUCCESS_TEXT } else { DANGER },
        });
    }
    draw_modern_button(
        ctx.surface,
        test_rc,
        test_label,
        ButtonStyle {
            variant: ButtonVariant::Primary,
            hovered: ctx.hovered == Some(ControlId::TestTranslate),
            disabled: test_disabled,
        },
        pt,
        ctx.texts,
    );
    if !test_disabled {
        ctx.hits.push(HitItem {
            id: ControlId::TestTranslate,
            rect: test_rc,
        });
    }

    cy + ai_card_h
}

fn render_ocr_tab(ctx: &mut PageCtx<'_, '_>, view: &TabView<'_>, mut cy: i32) -> i32 {
    let pt = ctx.pt;
    let s = ctx.scale();
    let cfg = view.config;
    let ix = ctx.inner_x();
    let path_h = ctx.path_row_height();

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
    let pill_text = if is_native_direct {
        "● 已就绪（内置直连模式）"
    } else if engine_ready {
        "● 已就绪"
    } else if cfg.ocr_fallback_windows {
        "○ 待配置（回退 Windows OCR）"
    } else {
        "○ 待配置"
    };
    let pill_text_w = measure_text_width(pill_text, TextStyle::UiCaption, s).ceil() as i32;
    let pill_w = (pill_text_w + (24.0 * s).round() as i32).max((96.0 * s).round() as i32);
    let pill_h = (28.0 * s).round() as i32;
    let pill_x = ctx.content_x + ctx.content_w - pt.card_pad_x - pill_w;
    let pill_rc = PhysicalRect::new(
        pill_x,
        ry + (pt.row_h - pill_h) / 2,
        pill_w as u32,
        pill_h as u32,
    );
    ctx.texts.push(TextRun {
        x: ix,
        y: ry,
        width: (pill_x - ix - (12.0 * s).round() as i32).max(80),
        height: pt.row_h,
        text: "当前引擎状态".into(),
        style: TextStyle::UiBody,
        align: TextAlign::Left,
        color: TOOLBAR_ICON,
    });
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
    cy += card1_h;

    if !matches!(cfg.ocr_engine.as_str(), "local" | "pp_ocr" | "ai") {
        return cy;
    }

    // 卡片 2：当前引擎专属参数配置（Windows 原生 OCR 无需参数，不展示空说明卡片）
    cy += (22.0 * s).round() as i32;
    ctx.draw_section_title(cy, "引擎参数配置");
    cy += (40.0 * s).round() as i32;

    match cfg.ocr_engine.as_str() {
        "local" => {
            let c2_h = pt.card_pad_y * 2 + pt.row_h + path_h * 3;
            draw_panel_card(
                ctx.surface,
                PhysicalRect::new(ctx.content_x, cy, ctx.content_w as u32, c2_h as u32),
                pt,
            );
            let mut r2 = cy + pt.card_pad_y;

            ctx.action_row(
                r2,
                "扫描本机 OCR 组件与运行库",
                "自动检测路径",
                124.0,
                ButtonVariant::Primary,
                false,
                ControlId::AutoDetectLocalOcr,
                true,
            );
            r2 += pt.row_h;

            let bridge_actions = ocr_path_actions(
                PathField::LocalOcrBridge,
                false,
                !cfg.local_ocr_bridge.trim().is_empty(),
            );
            r2 += ctx.path_preview_row(
                r2,
                "桥接程序路径",
                PathKind::File,
                &cfg.local_ocr_bridge,
                "未设置（可选）",
                &bridge_actions,
                true,
            );

            let exe_actions = ocr_path_actions(
                PathField::LocalOcrExe,
                false,
                !cfg.local_ocr_exe.trim().is_empty(),
            );
            r2 += ctx.path_preview_row(
                r2,
                "OCR 组件路径",
                PathKind::File,
                &cfg.local_ocr_exe,
                "未设置",
                &exe_actions,
                true,
            );

            let dir_actions = ocr_path_actions(
                PathField::LocalOcrDir,
                true,
                !cfg.local_ocr_dir.trim().is_empty(),
            );
            ctx.path_preview_row(
                r2,
                "运行库目录",
                PathKind::Folder,
                &cfg.local_ocr_dir,
                "未设置（可选）",
                &dir_actions,
                false,
            );
            cy + c2_h
        }
        "pp_ocr" => {
            let c2_h = pt.card_pad_y * 2 + path_h * 2;
            draw_panel_card(
                ctx.surface,
                PhysicalRect::new(ctx.content_x, cy, ctx.content_w as u32, c2_h as u32),
                pt,
            );
            let mut r2 = cy + pt.card_pad_y;

            let worker_actions = ocr_path_actions(
                PathField::PpOcrWorker,
                false,
                !cfg.pp_ocr_worker.trim().is_empty(),
            );
            r2 += ctx.path_preview_row(
                r2,
                "推理子进程路径",
                PathKind::File,
                &cfg.pp_ocr_worker,
                "未设置",
                &worker_actions,
                true,
            );

            let models_actions = ocr_path_actions(
                PathField::PpOcrModels,
                true,
                !cfg.pp_ocr_models.trim().is_empty(),
            );
            ctx.path_preview_row(
                r2,
                "模型目录路径",
                PathKind::Folder,
                &cfg.pp_ocr_models,
                "未设置",
                &models_actions,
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
                    "点击输入或粘贴 API Key",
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

            let test_w = (120.0 * s).round() as i32;
            let test_rc = PhysicalRect::new(
                ctx.content_x + ctx.content_w - pt.card_pad_x - test_w,
                r2 + (pt.row_h - pt.btn_h) / 2,
                test_w as u32,
                pt.btn_h as u32,
            );
            let test_disabled = view.ai_testing || !engine_ready;
            let test_label = if view.ai_testing {
                "正在测试..."
            } else {
                "测试 AI 连接"
            };
            let lbl_w = (88.0 * s).round() as i32;
            ctx.texts.push(TextRun {
                x: ix,
                y: r2,
                width: lbl_w,
                height: pt.row_h,
                text: "连接测试".into(),
                style: TextStyle::UiBody,
                align: TextAlign::Left,
                color: TOOLBAR_ICON,
            });
            if view.ai_testing {
                let status_x = ix + lbl_w + (8.0 * s).round() as i32;
                ctx.texts.push(TextRun {
                    x: status_x,
                    y: r2,
                    width: (test_rc.x - status_x - (12.0 * s).round() as i32).max(60),
                    height: pt.row_h,
                    text: "正在发送握手测试...".into(),
                    style: TextStyle::UiCaption,
                    align: TextAlign::LeftEllipsis,
                    color: TEXT_HINT,
                });
            } else if let Some((ok, msg)) = view.ai_test_status {
                let status_x = ix + lbl_w + (8.0 * s).round() as i32;
                ctx.texts.push(TextRun {
                    x: status_x,
                    y: r2,
                    width: (test_rc.x - status_x - (12.0 * s).round() as i32).max(60),
                    height: pt.row_h,
                    text: msg.clone(),
                    style: TextStyle::UiCaption,
                    align: TextAlign::LeftEllipsis,
                    color: if *ok { SUCCESS_TEXT } else { DANGER },
                });
            }
            draw_modern_button(
                ctx.surface,
                test_rc,
                test_label,
                ButtonStyle {
                    variant: ButtonVariant::Primary,
                    hovered: ctx.hovered == Some(ControlId::TestAiOcr),
                    disabled: test_disabled,
                },
                pt,
                ctx.texts,
            );
            if !test_disabled {
                ctx.hits.push(HitItem {
                    id: ControlId::TestAiOcr,
                    rect: test_rc,
                });
            }
            cy + c2_h
        }
        _ => cy,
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
        text: "全局快捷键（点击按键框录制，支持 ~ / F1~F24 / PrintScreen / 小键盘，或搭配 Ctrl / Alt / Shift 组合）".into(),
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
        target: HotkeyTarget::QuickCopy,
        label: "一键框选复制到剪贴板".into(),
        display: if cfg.hotkey_quick_copy.is_empty() {
            format!(
                "默认 ({})",
                view.active_hotkeys
                    .quick_copy
                    .as_deref()
                    .unwrap_or("未绑定")
            )
        } else {
            view.active_hotkeys
                .quick_copy
                .clone()
                .unwrap_or_else(|| format!("{} (被占用)", cfg.hotkey_quick_copy))
        },
        action_id: ControlId::ResetHotkey(HotkeyTarget::QuickCopy),
        action_label: "默认",
        action_enabled: !cfg.hotkey_quick_copy.is_empty(),
    });
    hk_rows.push(ShortcutRowKind::Hotkey {
        target: HotkeyTarget::DelayedCapture,
        label: format!(
            "延迟截图（{} 秒）",
            rustpin_platform::CAPTURE_DELAY_SECONDS[0]
        ),
        display: if cfg.hotkey_delayed_capture.is_empty() {
            "未绑定".into()
        } else {
            view.active_hotkeys
                .delayed_capture
                .clone()
                .unwrap_or_else(|| format!("{} (被占用)", cfg.hotkey_delayed_capture))
        },
        action_id: ControlId::ResetHotkey(HotkeyTarget::DelayedCapture),
        action_label: "清除",
        action_enabled: !cfg.hotkey_delayed_capture.is_empty(),
    });
    hk_rows.push(ShortcutRowKind::Hotkey {
        target: HotkeyTarget::Translate,
        label: "翻译截图（选区后直接翻译）".into(),
        display: if cfg.hotkey_translate.is_empty() {
            format!(
                "默认 ({})",
                view.active_hotkeys.translate.as_deref().unwrap_or("未绑定")
            )
        } else {
            view.active_hotkeys
                .translate
                .clone()
                .unwrap_or_else(|| cfg.hotkey_translate.clone())
        },
        action_id: ControlId::ResetHotkey(HotkeyTarget::Translate),
        action_label: "默认",
        action_enabled: !cfg.hotkey_translate.is_empty(),
    });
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

    // 2. 内置快捷键参考表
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

fn render_config_migration_tab(ctx: &mut PageCtx<'_, '_>, cy: i32) -> i32 {
    let pt = ctx.pt;
    let card_h = pt.card_pad_y * 2 + pt.row_h * 2;
    draw_panel_card(
        ctx.surface,
        PhysicalRect::new(ctx.content_x, cy, ctx.content_w as u32, card_h as u32),
        pt,
    );
    let mut ry = cy + pt.card_pad_y;

    ctx.action_row(
        ry,
        "导出当前配置",
        "导出配置",
        108.0,
        ButtonVariant::Primary,
        false,
        ControlId::ExportConfig,
        true,
    );
    ry += pt.row_h;

    ctx.action_row(
        ry,
        "导入配置文件",
        "导入配置",
        108.0,
        ButtonVariant::Secondary,
        false,
        ControlId::ImportConfig,
        false,
    );

    cy + card_h
}

fn render_about_tab(ctx: &mut PageCtx<'_, '_>, view: &TabView<'_>, cy: i32) -> i32 {
    let pt = ctx.pt;
    let s = ctx.scale();
    let card_x = ctx.content_x + (8.0 * s).round() as i32;
    let card_w = (ctx.content_w - (16.0 * s).round() as i32).max(1);
    let inner_x = card_x + (24.0 * s).round() as i32;
    let inner_w = (card_w - (48.0 * s).round() as i32).max(1);
    let button_gap = (10.0 * s).round() as i32;
    let button_w = ((inner_w - button_gap * 2) / 3).max(1);
    let compact_buttons = button_w < (88.0 * s).round() as i32;
    let footer_w = inner_w;
    let compact_footer = footer_w < (330.0 * s).round() as i32;
    let compact_links = footer_w < (390.0 * s).round() as i32;
    let hero_h = (410.0 * s).round() as i32
        + if compact_buttons {
            (58.0 * s).round() as i32
        } else {
            0
        }
        + if compact_footer {
            (24.0 * s).round() as i32
        } else {
            0
        }
        + if compact_links {
            (24.0 * s).round() as i32
        } else {
            0
        };
    let card = PhysicalRect::new(card_x, cy, card_w as u32, hero_h as u32);
    draw_panel_card(ctx.surface, card, pt);

    let app_icon_size = (64.0 * s).round().max(1.0) as u32;
    draw_app_icon(
        ctx.surface,
        PhysicalRect::new(
            card_x + (card_w - app_icon_size as i32) / 2,
            cy + (24.0 * s).round() as i32,
            app_icon_size,
            app_icon_size,
        ),
    );

    let title_y = cy + (122.0 * s).round() as i32;
    ctx.texts.push(TextRun {
        x: card_x,
        y: title_y,
        width: card_w,
        height: (43.0 * s).round() as i32,
        text: "RustPin".into(),
        style: TextStyle::UiTitle,
        align: TextAlign::Center,
        color: TOOLBAR_ICON,
    });
    let badge_y = cy + (180.0 * s).round() as i32;
    let badge_h = (28.0 * s).round() as i32;
    let ver = format!("v{CURRENT_VERSION}");
    let ver_w = (measure_text_width(&ver, TextStyle::MonoSemibold, s).ceil() as i32
        + (24.0 * s).round() as i32)
        .max((72.0 * s).round() as i32);
    let beta_tw = measure_text_width("Win64 · 单文件", TextStyle::UiCaption, s).ceil() as i32;
    let beta_w = beta_tw + (24.0 * s).round() as i32;
    let gap = (8.0 * s).round() as i32;
    let total_badge_w = ver_w + gap + beta_w;
    let badges_x = card_x + (card_w - total_badge_w) / 2;
    let ver_rc = PhysicalRect::new(badges_x, badge_y, ver_w as u32, badge_h as u32);
    let beta_rc = PhysicalRect::new(
        badges_x + ver_w + gap,
        badge_y,
        beta_w as u32,
        badge_h as u32,
    );
    ctx.surface
        .fill_rounded_rect(ver_rc, badge_h as f32 * 0.5, WHITE);
    ctx.surface
        .stroke_rounded_rect(ver_rc, badge_h as f32 * 0.5, 1.0, pt.border);
    ctx.texts.push(TextRun {
        x: ver_rc.x,
        y: ver_rc.y,
        width: ver_rc.width as i32,
        height: ver_rc.height as i32,
        text: ver,
        style: TextStyle::MonoSemibold,
        align: TextAlign::Center,
        color: TOOLBAR_ICON,
    });
    ctx.surface
        .fill_rounded_rect(beta_rc, badge_h as f32 * 0.5, SUCCESS_SOFT);
    ctx.texts.push(TextRun {
        x: beta_rc.x,
        y: beta_rc.y,
        width: beta_rc.width as i32,
        height: beta_rc.height as i32,
        text: "Win64 · 单文件".into(),
        style: TextStyle::UiCaption,
        align: TextAlign::Center,
        color: SUCCESS_TEXT,
    });
    ctx.texts.push(TextRun {
        x: card_x + (24.0 * s).round() as i32,
        y: cy + (220.0 * s).round() as i32,
        width: card_w - (48.0 * s).round() as i32,
        height: (26.0 * s).round() as i32,
        text: "轻巧、顺手，专注每一次屏幕表达".into(),
        style: TextStyle::UiBody,
        align: TextAlign::Center,
        color: TEXT_HINT,
    });
    if let Some(latest) = view.update_available {
        ctx.texts.push(TextRun {
            x: card_x + 24,
            y: cy + (246.0 * s).round() as i32,
            width: card_w - 48,
            height: (22.0 * s).round() as i32,
            text: format!("新版本 {latest} 已可用"),
            style: TextStyle::UiCaption,
            align: TextAlign::Center,
            color: SUCCESS_TEXT,
        });
    }

    // 三个横向主操作：检查更新保持唯一的主按钮，其余入口使用清晰的白底描边按钮。
    let button_h = (40.0 * s).round() as i32;
    let button_y = cy + (270.0 * s).round() as i32;
    let update_label = if view.update_installing {
        "正在更新..."
    } else if view.update_checking {
        "正在检查..."
    } else if view.update_available.is_some() {
        "立即更新"
    } else {
        "检查更新"
    };
    let update_disabled = view.update_checking || view.update_installing;
    let actions = [
        (
            update_label,
            ButtonVariant::Primary,
            update_disabled,
            ControlId::CheckUpdate,
        ),
        (
            "反馈问题",
            ButtonVariant::Secondary,
            false,
            ControlId::OpenIssue,
        ),
        (
            "开源仓库",
            ButtonVariant::Secondary,
            false,
            ControlId::OpenRepository,
        ),
    ];
    for (index, (label, variant, disabled, id)) in actions.into_iter().enumerate() {
        let rect = if compact_buttons {
            let secondary_w = ((inner_w - button_gap) / 2).max(1);
            if index == 0 {
                PhysicalRect::new(inner_x, button_y, inner_w as u32, button_h as u32)
            } else {
                PhysicalRect::new(
                    inner_x + (index - 1) as i32 * (secondary_w + button_gap),
                    button_y + button_h + button_gap,
                    secondary_w as u32,
                    button_h as u32,
                )
            }
        } else {
            PhysicalRect::new(
                inner_x + index as i32 * (button_w + button_gap),
                button_y,
                button_w as u32,
                button_h as u32,
            )
        };
        draw_modern_button(
            ctx.surface,
            rect,
            label,
            ButtonStyle {
                variant,
                hovered: ctx.hovered == Some(id),
                disabled,
            },
            pt,
            ctx.texts,
        );
        if id == ControlId::OpenRepository {
            if let Some(label_run) = ctx.texts.last_mut() {
                let icon_size = (17.0 * s).round() as i32;
                let gap = measure_text_width(" ", label_run.style, s).round() as i32;
                let text_w = measure_text_width(label, label_run.style, s).ceil() as i32;
                let group_w = icon_size + gap + text_w;
                label_run.x = rect.x + (rect.width as i32 - group_w) / 2 + icon_size + gap;
                label_run.width = text_w;
            }
            let text_run = ctx.texts.last().expect("button text");
            let icon_cx = text_run.x as f32
                - measure_text_width(" ", text_run.style, s).round()
                - (17.0 * s).round() * 0.5;
            draw_github_icon(
                ctx.surface,
                icon_cx,
                rect.y as f32 + rect.height as f32 * 0.5,
                (17.0 * s).round(),
                if ctx.hovered == Some(id) {
                    pt.accent
                } else {
                    TOOLBAR_ICON
                },
            );
        }
        if !disabled {
            ctx.hits.push(HitItem { id, rect });
        }
    }

    // 底部由状态、更新源与配置动作组成，保留功能但降低视觉权重。
    let footer_y = cy
        + if compact_buttons {
            (270.0 * s).round() as i32 + button_h * 2 + button_gap + (12.0 * s).round() as i32
        } else {
            (325.0 * s).round() as i32
        };
    let footer_x = card_x + (24.0 * s).round() as i32;
    let footer_w = inner_w;
    ctx.surface
        .fill_rect(footer_x, footer_y, footer_w, 1, PANEL_DIVIDER);
    let status = if let Some((ok, msg, _)) = view.update_status {
        (msg.clone(), if *ok { SUCCESS_TEXT } else { DANGER })
    } else if view.update_installing {
        ("正在下载并校验更新".into(), TEXT_HINT)
    } else if view.update_checking {
        ("正在检查更新".into(), TEXT_HINT)
    } else {
        ("尚未检查更新".into(), TEXT_HINT)
    };
    ctx.texts.push(TextRun {
        x: footer_x,
        y: footer_y + (9.0 * s).round() as i32,
        width: if compact_footer {
            footer_w
        } else {
            (footer_w * 55 / 100).max(120)
        },
        height: (24.0 * s).round() as i32,
        text: status.0,
        style: TextStyle::UiCaption,
        align: TextAlign::LeftEllipsis,
        color: status.1,
    });
    let source = UPDATE_SOURCE_OPTIONS
        .iter()
        .find(|(key, _)| *key == view.config.update_source)
        .map(|(_, label)| *label)
        .unwrap_or(UPDATE_SOURCE_OPTIONS[0].1);
    let dropdown_w = if compact_footer {
        ((footer_w - (8.0 * s).round() as i32) / 2).max(1)
    } else {
        (104.0 * s).round() as i32
    };
    let dropdown_h = (30.0 * s).round() as i32;
    let dropdown = PhysicalRect::new(
        footer_x + footer_w - dropdown_w,
        footer_y + (if compact_footer { 31.0 } else { 6.0 } * s).round() as i32,
        dropdown_w as u32,
        dropdown_h as u32,
    );
    draw_modern_button(
        ctx.surface,
        dropdown,
        &format!("{source} ▾"),
        ButtonStyle {
            variant: ButtonVariant::Secondary,
            hovered: ctx.hovered == Some(ControlId::Dropdown(DropdownId::UpdateSource)),
            disabled: view.update_checking || view.update_installing,
        },
        pt,
        ctx.texts,
    );
    if !view.update_checking && !view.update_installing {
        ctx.hits.push(HitItem {
            id: ControlId::Dropdown(DropdownId::UpdateSource),
            rect: dropdown,
        });
    }
    let auto_w = if compact_footer {
        dropdown_w
    } else {
        (92.0 * s).round() as i32
    };
    let auto_rect = PhysicalRect::new(
        if compact_footer {
            footer_x
        } else {
            dropdown.x - auto_w - (8.0 * s).round() as i32
        },
        dropdown.y,
        auto_w as u32,
        dropdown_h as u32,
    );
    let interval_label = UPDATE_INTERVAL_OPTIONS
        .iter()
        .find(|(key, _)| *key == view.config.update_check_interval)
        .map(|(_, label)| *label)
        .unwrap_or("每天");
    draw_modern_button(
        ctx.surface,
        auto_rect,
        &format!("{interval_label} ▾"),
        ButtonStyle {
            variant: ButtonVariant::Secondary,
            hovered: ctx.hovered == Some(ControlId::Dropdown(DropdownId::UpdateInterval)),
            disabled: false,
        },
        pt,
        ctx.texts,
    );
    ctx.hits.push(HitItem {
        id: ControlId::Dropdown(DropdownId::UpdateInterval),
        rect: auto_rect,
    });
    if view.update_installing {
        if let Some(progress) = view.download_progress {
            let bar_y = footer_y + (38.0 * s).round() as i32;
            let bar_w = footer_w;
            let bar_h = (3.0 * s).round().max(2.0) as u32;
            ctx.surface.fill_rounded_rect(
                PhysicalRect::new(footer_x, bar_y, bar_w as u32, bar_h),
                bar_h as f32 / 2.0,
                PANEL_DIVIDER,
            );
            if let Some(total) = progress.total {
                let filled = (bar_w as u64 * progress.received.min(total) / total.max(1)) as u32;
                if filled > 0 {
                    ctx.surface.fill_rounded_rect(
                        PhysicalRect::new(footer_x, bar_y, filled, bar_h),
                        bar_h as f32 / 2.0,
                        pt.accent,
                    );
                }
            } else {
                let moving_w = (bar_w / 4).max(18) as u32;
                let travel = (bar_w as u32 - moving_w).max(1) as u64;
                let phase = progress.received / (64 * 1024) % (travel * 2);
                let x = footer_x + phase.min(travel).min(travel * 2 - phase) as i32;
                ctx.surface.fill_rounded_rect(
                    PhysicalRect::new(x, bar_y, moving_w, bar_h),
                    bar_h as f32 / 2.0,
                    pt.accent,
                );
            }
        }
    }

    let links = [
        ("打开目录", 88, ControlId::OpenConfigDir),
        ("导出日志", 88, ControlId::ExportLog),
    ];
    let link_y = footer_y + (if compact_footer { 69.0 } else { 45.0 } * s).round() as i32;
    let mut link_x = footer_x;
    for (index, (label, width, id)) in links.into_iter().enumerate() {
        let w = if compact_links {
            ((footer_w - (10.0 * s).round() as i32) / 2).max(1)
        } else {
            (width as f32 * s).round() as i32
        };
        let link_rect = if compact_links {
            let row = index as i32 / 2;
            let col = index as i32 % 2;
            PhysicalRect::new(
                footer_x + col * (w + (10.0 * s).round() as i32),
                link_y + row * (24.0 * s).round() as i32,
                w as u32,
                (24.0 * s).round() as u32,
            )
        } else {
            PhysicalRect::new(link_x, link_y, w as u32, (24.0 * s).round() as u32)
        };
        ctx.texts.push(TextRun {
            x: link_rect.x,
            y: link_rect.y,
            width: link_rect.width as i32,
            height: link_rect.height as i32,
            text: label.into(),
            style: TextStyle::UiCaption,
            align: TextAlign::Left,
            color: TEXT_HINT,
        });
        ctx.hits.push(HitItem {
            id,
            rect: link_rect,
        });
        link_x += w + (10.0 * s).round() as i32;
    }

    let footer_bottom = footer_y
        + (if compact_footer { 98.0 } else { 74.0 } * s).round() as i32
        + if compact_links {
            (24.0 * s).round() as i32
        } else {
            0
        };
    if footer_bottom > card.bottom() {
        return footer_bottom + (10.0 * s).round() as i32;
    }
    card.bottom() + (20.0 * s).round() as i32
}
