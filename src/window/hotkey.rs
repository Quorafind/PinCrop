//! 全局快捷键管理（RegisterHotKey）、序列化编解码与动态重绑。

use windows::Win32::{
    Foundation::HWND,
    UI::Input::KeyboardAndMouse::{
        HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, RegisterHotKey,
        UnregisterHotKey,
    },
};

pub const HOTKEY_NEW_FLOAT: i32 = 1;
pub const HOTKEY_TOGGLE_ALL: i32 = 2;
pub const HOTKEY_ESCAPE_THROUGH: i32 = 3;
pub const HOTKEY_SMART_CROP: i32 = 4;

/// PinCrop 支持自定义的全局快捷键动作。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HotkeyAction {
    NewFloat,
    SmartCrop,
    ToggleAll,
    EscapeThrough,
}

impl HotkeyAction {
    pub const COUNT: usize = 4;

    pub const ALL: [HotkeyAction; Self::COUNT] = [
        HotkeyAction::NewFloat,
        HotkeyAction::SmartCrop,
        HotkeyAction::ToggleAll,
        HotkeyAction::EscapeThrough,
    ];

    pub const fn id(self) -> i32 {
        match self {
            Self::NewFloat => HOTKEY_NEW_FLOAT,
            Self::SmartCrop => HOTKEY_SMART_CROP,
            Self::ToggleAll => HOTKEY_TOGGLE_ALL,
            Self::EscapeThrough => HOTKEY_ESCAPE_THROUGH,
        }
    }

    pub const fn index(self) -> usize {
        match self {
            Self::NewFloat => 0,
            Self::SmartCrop => 1,
            Self::ToggleAll => 2,
            Self::EscapeThrough => 3,
        }
    }

    pub const fn title(self) -> &'static str {
        match self {
            Self::NewFloat => "屏幕拾取器",
            Self::SmartCrop => "聚焦程序智能裁剪",
            Self::ToggleAll => "隐藏 / 恢复全部浮窗",
            Self::EscapeThrough => "点击穿透逃生",
        }
    }

    pub const fn description(self) -> &'static str {
        match self {
            Self::NewFloat => "打开全屏拾取器新建浮窗（单击选程序 / 拖拽框选 / Alt+拖拽窗口局部）",
            Self::SmartCrop => "自动识别当前前台程序并切换最适配方案裁剪（终端矢量 / 网页扩展 / 窗口局部）",
            Self::ToggleAll => "一键隐藏或恢复显示全部活跃浮窗",
            Self::EscapeThrough => "一键解除所有穿透浮窗，再次按下可恢复穿透状态",
        }
    }
}

/// 单条全局快捷键绑定（修饰键 + Win32 虚拟键码）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct HotkeyBinding {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub vk: u32,
}

impl HotkeyBinding {
    pub const fn new(ctrl: bool, alt: bool, shift: bool, vk: u32) -> Self {
        Self {
            ctrl,
            alt,
            shift,
            vk,
        }
    }

    /// 校验绑定是否合法：普通按键必须至少搭配 Ctrl/Alt/Shift 之一；F1-F12 允许单键。
    pub fn is_valid(self) -> bool {
        if vk_to_key_name(self.vk).is_none() {
            return false;
        }
        let is_fn_key = (0x70..=0x7B).contains(&self.vk);
        self.ctrl || self.alt || self.shift || is_fn_key
    }

    pub fn to_win32_mods(self) -> HOT_KEY_MODIFIERS {
        let mut mods = MOD_NOREPEAT;
        if self.ctrl {
            mods |= MOD_CONTROL;
        }
        if self.alt {
            mods |= MOD_ALT;
        }
        if self.shift {
            mods |= MOD_SHIFT;
        }
        mods
    }

    pub fn format_display(self) -> String {
        let mut parts: Vec<String> = Vec::with_capacity(4);
        if self.ctrl {
            parts.push("Ctrl".to_string());
        }
        if self.alt {
            parts.push("Alt".to_string());
        }
        if self.shift {
            parts.push("Shift".to_string());
        }
        if let Some(name) = vk_to_key_name(self.vk) {
            parts.push(name);
        }
        parts.join("+")
    }

    pub fn parse(raw: &str) -> Option<Self> {
        let mut ctrl = false;
        let mut alt = false;
        let mut shift = false;
        let mut vk: Option<u32> = None;

        for token in raw.split('+').map(str::trim).filter(|s| !s.is_empty()) {
            let lower = token.to_ascii_lowercase();
            match lower.as_str() {
                "ctrl" | "control" => ctrl = true,
                "alt" | "option" => alt = true,
                "shift" => shift = true,
                _ => {
                    if vk.is_some() {
                        return None;
                    }
                    vk = key_name_to_vk(&lower);
                    vk?;
                }
            }
        }

        let binding = Self {
            ctrl,
            alt,
            shift,
            vk: vk?,
        };
        binding.is_valid().then_some(binding)
    }
}

/// 全局快捷键完整配置。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HotkeyConfig {
    pub new_float: HotkeyBinding,
    pub smart_crop: HotkeyBinding,
    pub toggle_all: HotkeyBinding,
    pub escape_through: HotkeyBinding,
}

impl Default for HotkeyConfig {
    fn default() -> Self {
        Self {
            new_float: HotkeyBinding::new(true, true, false, b'N' as u32),
            smart_crop: HotkeyBinding::new(true, true, false, b'C' as u32),
            toggle_all: HotkeyBinding::new(true, true, false, b'H' as u32),
            escape_through: HotkeyBinding::new(true, true, false, b'T' as u32),
        }
    }
}

impl HotkeyConfig {
    pub const fn get(&self, action: HotkeyAction) -> HotkeyBinding {
        match action {
            HotkeyAction::NewFloat => self.new_float,
            HotkeyAction::SmartCrop => self.smart_crop,
            HotkeyAction::ToggleAll => self.toggle_all,
            HotkeyAction::EscapeThrough => self.escape_through,
        }
    }

    pub fn set(&mut self, action: HotkeyAction, binding: HotkeyBinding) {
        match action {
            HotkeyAction::NewFloat => self.new_float = binding,
            HotkeyAction::SmartCrop => self.smart_crop = binding,
            HotkeyAction::ToggleAll => self.toggle_all = binding,
            HotkeyAction::EscapeThrough => self.escape_through = binding,
        }
    }

    /// 检查 `binding` 是否与除 `action` 外的另一条 PinCrop 全局热键冲突。
    pub fn conflict_with(&self, action: HotkeyAction, binding: HotkeyBinding) -> Option<HotkeyAction> {
        HotkeyAction::ALL
            .into_iter()
            .find(|&other| other != action && self.get(other) == binding)
    }
}

pub fn vk_to_key_name(vk: u32) -> Option<String> {
    if (b'A' as u32..=b'Z' as u32).contains(&vk) || (b'0' as u32..=b'9' as u32).contains(&vk) {
        return Some((vk as u8 as char).to_string());
    }
    if (0x70..=0x7B).contains(&vk) {
        return Some(format!("F{}", vk - 0x70 + 1));
    }
    let name = match vk {
        0x20 => "Space",
        0x09 => "Tab",
        0x0D => "Enter",
        0x08 => "Backspace",
        0x2E => "Delete",
        0x21 => "PageUp",
        0x22 => "PageDown",
        0x23 => "End",
        0x24 => "Home",
        0x25 => "Left",
        0x26 => "Up",
        0x27 => "Right",
        0x28 => "Down",
        0xBD => "-",
        0xBB => "=",
        0xDB => "[",
        0xDD => "]",
        0xBA => ";",
        0xDE => "'",
        0xBC => ",",
        0xBE => ".",
        0xBF => "/",
        0xC0 => "`",
        _ => return None,
    };
    Some(name.to_string())
}

pub fn key_name_to_vk(lower: &str) -> Option<u32> {
    if lower.len() == 1 {
        let b = lower.as_bytes()[0];
        if b.is_ascii_lowercase() {
            return Some(b.to_ascii_uppercase() as u32);
        }
        if b.is_ascii_digit() {
            return Some(b as u32);
        }
    }
    if let Some(rest) = lower.strip_prefix('f') {
        if let Ok(n) = rest.parse::<u32>() {
            if (1..=12).contains(&n) {
                return Some(0x70 + n - 1);
            }
        }
    }
    let vk = match lower {
        "space" => 0x20,
        "tab" => 0x09,
        "enter" | "return" => 0x0D,
        "backspace" => 0x08,
        "delete" | "del" => 0x2E,
        "pageup" | "pgup" => 0x21,
        "pagedown" | "pgdn" => 0x22,
        "end" => 0x23,
        "home" => 0x24,
        "left" => 0x25,
        "up" => 0x26,
        "right" => 0x27,
        "down" => 0x28,
        "-" | "minus" => 0xBD,
        "=" | "equal" => 0xBB,
        "[" => 0xDB,
        "]" => 0xDD,
        ";" => 0xBA,
        "'" => 0xDE,
        "," => 0xBC,
        "." => 0xBE,
        "/" => 0xBF,
        "`" => 0xC0,
        _ => return None,
    };
    Some(vk)
}

pub struct HotkeyManager {
    hwnd: HWND,
    registered: Vec<i32>,
    suspended: bool,
}

impl HotkeyManager {
    pub fn register(hwnd: HWND, config: &HotkeyConfig) -> (Self, [bool; HotkeyAction::COUNT]) {
        let mut mgr = Self {
            hwnd,
            registered: Vec::new(),
            suspended: false,
        };
        let status = mgr.apply_config(config);
        (mgr, status)
    }

    pub fn register_defaults(hwnd: HWND) -> Self {
        Self::register(hwnd, &HotkeyConfig::default()).0
    }

    pub fn unregister_all(&mut self) {
        for id in self.registered.drain(..) {
            unsafe {
                let _ = UnregisterHotKey(Some(self.hwnd), id);
            }
        }
    }

    /// 录制快捷键时临时挂起旧热键（防止按下旧组合键触发系统动作）；结束录制后自动恢复。
    pub fn set_suspended(
        &mut self,
        suspended: bool,
        config: &HotkeyConfig,
    ) -> [bool; HotkeyAction::COUNT] {
        self.suspended = suspended;
        if suspended {
            self.unregister_all();
            [true; HotkeyAction::COUNT]
        } else {
            self.apply_config(config)
        }
    }

    pub fn apply_config(&mut self, config: &HotkeyConfig) -> [bool; HotkeyAction::COUNT] {
        self.unregister_all();
        if self.suspended {
            return [true; HotkeyAction::COUNT];
        }
        let mut status = [false; HotkeyAction::COUNT];
        for action in HotkeyAction::ALL {
            let binding = config.get(action);
            if !binding.is_valid() {
                continue;
            }
            let id = action.id();
            if unsafe {
                RegisterHotKey(Some(self.hwnd), id, binding.to_win32_mods(), binding.vk)
            }
            .is_ok()
            {
                self.registered.push(id);
                status[action.index()] = true;
            } else {
                eprintln!(
                    "[PinCrop] 全局热键注册失败 (id={id}, {})，可能已被其他程序占用",
                    binding.format_display()
                );
            }
        }
        status
    }
}

impl Drop for HotkeyManager {
    fn drop(&mut self) {
        self.unregister_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hotkey_binding_parse_and_display_roundtrip() {
        let defaults = HotkeyConfig::default();
        for action in HotkeyAction::ALL {
            let b = defaults.get(action);
            let s = b.format_display();
            assert_eq!(HotkeyBinding::parse(&s), Some(b));
        }

        let custom = HotkeyBinding::parse("ctrl+shift+f9").expect("parse f9");
        assert_eq!(custom, HotkeyBinding::new(true, false, true, 0x78));
        assert_eq!(custom.format_display(), "Ctrl+Shift+F9");

        // 单个普通字母键必须被拒绝（防止劫持打字），F1-F12 单键允许
        assert!(HotkeyBinding::parse("A").is_none());
        assert_eq!(
            HotkeyBinding::parse("F8"),
            Some(HotkeyBinding::new(false, false, false, 0x77))
        );
    }

    #[test]
    fn hotkey_config_detects_internal_conflict() {
        let cfg = HotkeyConfig::default();
        assert_eq!(cfg.smart_crop.format_display(), "Ctrl+Alt+C");
        assert_eq!(
            cfg.conflict_with(HotkeyAction::NewFloat, cfg.smart_crop),
            Some(HotkeyAction::SmartCrop)
        );
        assert_eq!(
            cfg.conflict_with(HotkeyAction::NewFloat, cfg.toggle_all),
            Some(HotkeyAction::ToggleAll)
        );
        assert_eq!(
            cfg.conflict_with(HotkeyAction::NewFloat, cfg.new_float),
            None
        );
    }
}
