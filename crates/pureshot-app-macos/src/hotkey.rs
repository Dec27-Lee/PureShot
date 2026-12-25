//! 全局热键：基于 Carbon HIToolbox 的 `RegisterEventHotKey` 注册。
//!
//! 直接用 `#[link]` 声明 Carbon C API，不新增依赖。使用约定：
//! 1. 主线程调用 [`install_handler`] 安装一次 Carbon 事件回调（闭包收到热键 id）；
//! 2. 用 [`HotkeyManager::register`] 注册具体热键，`Drop` 时自动注销；
//! 3. Carbon 事件由 AppKit 主事件循环派发，壳层需先进入 `NSApplication::run`。
//!
//! 注意：本机是 Windows，模块只在 macOS 目标下编译；热键的真实触发需要
//! 在真实 Mac 上验收（见 `docs/platform/macos-facts.md`）。

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::marker::PhantomData;
use std::rc::Rc;

/// 热键回调：收到被触发热键的 id。
type HotkeyCallback = Rc<dyn Fn(u32)>;

// ---- Carbon 类型（与 HIToolbox 头文件布局一致） ----

/// `OSStatus`：32 位有符号状态码，`noErr` 为 0。
type OSStatus = i32;
/// `EventTargetRef`：不透明事件目标引用。
type EventTargetRef = *mut c_void;
/// `EventHotKeyRef`：不透明热键引用。
type EventHotKeyRef = *mut c_void;
/// `EventHandlerRef`：不透明事件处理器引用。
type EventHandlerRef = *mut c_void;
/// `EventRef`：不透明事件引用。
type EventRef = *mut c_void;
/// `EventHandlerCallRef`：不透明处理器调用引用。
type EventHandlerCallRef = *mut c_void;

/// `EventHotKeyID`：注册时携带的签名与 id，事件回调按 `id` 区分热键。
#[repr(C)]
#[derive(Clone, Copy)]
struct EventHotKeyID {
    /// 四字符签名（OSType）。
    signature: u32,
    /// 调用方自定义 id。
    id: u32,
}

/// `EventTypeSpec`：事件类 + 事件类型。
#[repr(C)]
struct EventTypeSpec {
    /// 事件类（OSType）。
    event_class: u32,
    /// 事件类型。
    event_kind: u32,
}

/// `EventHandlerUPP`：Carbon 事件回调函数指针（可空）。
type EventHandlerUPP = Option<
    unsafe extern "C" fn(
        call_ref: EventHandlerCallRef,
        event: EventRef,
        user_data: *mut c_void,
    ) -> OSStatus,
>;

// 说明：`ItemCount` / `ByteCount` 在 64 位 macOS 头文件中是 `unsigned long`，
// 这里用 `usize` 表达；即便某些 SDK 定义为 32 位，整数参数按寄存器传递也兼容。
#[link(name = "Carbon", kind = "framework")]
extern "C" {
    /// 注册全局热键；`options` 传 0（`kEventHotKeyNoOptions`）。
    fn RegisterEventHotKey(
        hot_key_code: u32,
        hot_key_modifiers: u32,
        hot_key_id: EventHotKeyID,
        target: EventTargetRef,
        options: u32,
        out_ref: *mut EventHotKeyRef,
    ) -> OSStatus;

    /// 注销全局热键。
    fn UnregisterEventHotKey(hot_key: EventHotKeyRef) -> OSStatus;

    /// 取应用级事件目标，热键与事件处理器都挂在它上面。
    fn GetApplicationEventTarget() -> EventTargetRef;

    /// 安装 Carbon 事件处理器。
    fn InstallEventHandler(
        target: EventTargetRef,
        handler: EventHandlerUPP,
        num_types: usize,
        event_types: *const EventTypeSpec,
        user_data: *mut c_void,
        out_ref: *mut EventHandlerRef,
    ) -> OSStatus;

    /// 从事件中读取参数（用于取出 `EventHotKeyID`）。
    fn GetEventParameter(
        event: EventRef,
        name: u32,
        desired_type: u32,
        actual_type: *mut u32,
        buffer_size: usize,
        actual_size: *mut usize,
        data: *mut c_void,
    ) -> OSStatus;
}

// ---- Carbon 常量 ----

/// `noErr`。
const NO_ERR: OSStatus = 0;
/// `eventNotHandledErr`：签名不匹配时让其他处理器继续处理。
const EVENT_NOT_HANDLED: OSStatus = -9874;
/// `paramErr`：参数错误，用于成功返回却拿到空引用的防御路径。
const PARAM_ERR: OSStatus = -50;
/// 四字符签名 `'PSHK'`。
const HOTKEY_SIGNATURE: u32 = 0x5053_484B;
/// `kEventClassKeyboard`（`'keyb'`）。
const EVENT_CLASS_KEYBOARD: u32 = 0x6B65_7962;
/// `kEventHotKeyPressed`。
const EVENT_HOTKEY_PRESSED: u32 = 5;
/// `kEventParamDirectObject`（`'----'`）。
const PARAM_DIRECT_OBJECT: u32 = 0x2D2D_2D2D;
/// `typeEventHotKeyID`（`'hkid'`）。
const TYPE_EVENT_HOTKEY_ID: u32 = 0x686B_6964;

/// `cmdKey`：Command。
const CMD_KEY: u32 = 0x0100;
/// `shiftKey`：Shift。
const SHIFT_KEY: u32 = 0x0200;
/// `optionKey`：Option / Alt。
const OPTION_KEY: u32 = 0x0800;
/// `controlKey`：Control。
const CONTROL_KEY: u32 = 0x1000;

/// 解析后的热键定义：macOS 虚拟键码 + Carbon 修饰键位。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HotkeySpec {
    /// `kVK_*` 虚拟键码。
    pub key_code: u32,
    /// Carbon 修饰键位组合（cmdKey/shiftKey/optionKey/controlKey）。
    pub modifiers: u32,
}

/// 解析热键字符串，大小写不敏感。
///
/// 支持 `Ctrl/Control`、`Shift`、`Alt/Option/Opt`、`Cmd/Command` 修饰键，
/// 主键支持 A-Z、0-9、F1-F24 与方向键（`Left`/`Right`/`Up`/`Down`，含
/// `LeftArrow` 等别名）。格式为 `修饰键+…+主键`，主键必须恰好一个；
/// 允许不带修饰键，也允许修饰键重复（按位或）。
pub fn parse(spec: &str) -> Option<HotkeySpec> {
    let mut modifiers = 0u32;
    let mut key_code: Option<u32> = None;

    for raw in spec.split('+') {
        let token = raw.trim();
        if token.is_empty() {
            // 空串、`Ctrl++`、结尾多一个 `+` 等均视为非法。
            return None;
        }
        if let Some(mask) = modifier_mask(token) {
            modifiers |= mask;
            continue;
        }
        // 已经有主键，说明出现了两个主键（如 `A+B`）。
        if key_code.is_some() {
            return None;
        }
        key_code = Some(key_code_for(token)?);
    }

    Some(HotkeySpec {
        key_code: key_code?,
        modifiers,
    })
}

fn modifier_mask(name: &str) -> Option<u32> {
    if name.eq_ignore_ascii_case("ctrl") || name.eq_ignore_ascii_case("control") {
        Some(CONTROL_KEY)
    } else if name.eq_ignore_ascii_case("shift") {
        Some(SHIFT_KEY)
    } else if name.eq_ignore_ascii_case("alt")
        || name.eq_ignore_ascii_case("option")
        || name.eq_ignore_ascii_case("opt")
    {
        Some(OPTION_KEY)
    } else if name.eq_ignore_ascii_case("cmd") || name.eq_ignore_ascii_case("command") {
        Some(CMD_KEY)
    } else {
        None
    }
}

/// 键名到 macOS 虚拟键码（`kVK_*`）的映射。
fn key_code_for(name: &str) -> Option<u32> {
    // F21-F24 在 Carbon `Events.h` 中没有正式常量，现代 Apple 键盘也没有这些
    // 物理键；这里沿用历史键码 0x5B-0x5E，注册失败时 RegisterEventHotKey 会返回错误。
    let key_code = match name.to_ascii_uppercase().as_str() {
        // 字母（kVK_ANSI_*）
        "A" => 0x00,
        "S" => 0x01,
        "D" => 0x02,
        "F" => 0x03,
        "H" => 0x04,
        "G" => 0x05,
        "Z" => 0x06,
        "X" => 0x07,
        "C" => 0x08,
        "V" => 0x09,
        "B" => 0x0B,
        "Q" => 0x0C,
        "W" => 0x0D,
        "E" => 0x0E,
        "R" => 0x0F,
        "Y" => 0x10,
        "T" => 0x11,
        "O" => 0x1F,
        "U" => 0x20,
        "I" => 0x22,
        "P" => 0x23,
        "L" => 0x25,
        "J" => 0x26,
        "K" => 0x28,
        "N" => 0x2D,
        "M" => 0x2E,
        // 数字（主键盘区）
        "1" => 0x12,
        "2" => 0x13,
        "3" => 0x14,
        "4" => 0x15,
        "6" => 0x16,
        "5" => 0x17,
        "9" => 0x19,
        "7" => 0x1A,
        "8" => 0x1C,
        "0" => 0x1D,
        // 功能键（kVK_F*）
        "F1" => 0x7A,
        "F2" => 0x78,
        "F3" => 0x63,
        "F4" => 0x76,
        "F5" => 0x60,
        "F6" => 0x61,
        "F7" => 0x62,
        "F8" => 0x64,
        "F9" => 0x65,
        "F10" => 0x6D,
        "F11" => 0x67,
        "F12" => 0x6F,
        "F13" => 0x69,
        "F14" => 0x6B,
        "F15" => 0x71,
        "F16" => 0x6A,
        "F17" => 0x40,
        "F18" => 0x4F,
        "F19" => 0x50,
        "F20" => 0x5A,
        "F21" => 0x5B,
        "F22" => 0x5C,
        "F23" => 0x5D,
        "F24" => 0x5E,
        // 方向键（kVK_*Arrow）
        "LEFT" | "LEFTARROW" | "ARROWLEFT" => 0x7B,
        "RIGHT" | "RIGHTARROW" | "ARROWRIGHT" => 0x7C,
        "DOWN" | "DOWNARROW" | "ARROWDOWN" => 0x7D,
        "UP" | "UPARROW" | "ARROWUP" => 0x7E,
        _ => return None,
    };
    Some(key_code)
}

// ---- 事件回调 ----

thread_local! {
    /// 事件回调闭包；Carbon 事件在应用主线程派发，因此按线程存放即可。
    static HOTKEY_CALLBACK: RefCell<Option<HotkeyCallback>> = const { RefCell::new(None) };
    /// 是否已安装 Carbon 事件处理器，避免重复安装导致同一事件多次回调。
    static HANDLER_INSTALLED: Cell<bool> = const { Cell::new(false) };
}

/// 安装全局热键事件回调；重复调用会替换回调，但只安装一次 Carbon 处理器。
///
/// 必须在主线程、`NSApplication::run` 之前调用。返回 Carbon `OSStatus`（0 表示成功）。
pub fn install_handler(callback: impl Fn(u32) + 'static) -> Result<(), i32> {
    HOTKEY_CALLBACK.with(|slot| {
        *slot.borrow_mut() = Some(Rc::new(callback));
    });

    if HANDLER_INSTALLED.with(Cell::get) {
        return Ok(());
    }

    let event_type = EventTypeSpec {
        event_class: EVENT_CLASS_KEYBOARD,
        event_kind: EVENT_HOTKEY_PRESSED,
    };
    let mut handler_ref: EventHandlerRef = std::ptr::null_mut();
    // SAFETY: 事件类型与回调签名符合 Carbon 定义，user_data 不使用。
    let status = unsafe {
        InstallEventHandler(
            GetApplicationEventTarget(),
            Some(hotkey_event_handler),
            1,
            &event_type,
            std::ptr::null_mut(),
            &mut handler_ref,
        )
    };
    if status != NO_ERR {
        return Err(status);
    }
    HANDLER_INSTALLED.with(|installed| installed.set(true));
    Ok(())
}

/// Carbon 事件入口：取出 `EventHotKeyID`，签名匹配时调用已注册闭包。
unsafe extern "C" fn hotkey_event_handler(
    _call_ref: EventHandlerCallRef,
    event: EventRef,
    _user_data: *mut c_void,
) -> OSStatus {
    let mut hotkey_id = EventHotKeyID {
        signature: 0,
        id: 0,
    };
    // SAFETY: 事件由 Carbon 传入且有效；参数名/类型与 kEventHotKeyPressed 约定一致。
    let status = unsafe {
        GetEventParameter(
            event,
            PARAM_DIRECT_OBJECT,
            TYPE_EVENT_HOTKEY_ID,
            std::ptr::null_mut(),
            std::mem::size_of::<EventHotKeyID>(),
            std::ptr::null_mut(),
            (&mut hotkey_id as *mut EventHotKeyID).cast(),
        )
    };
    if status != NO_ERR || hotkey_id.signature != HOTKEY_SIGNATURE {
        return EVENT_NOT_HANDLED;
    }

    // 先克隆 Rc 再调用，避免闭包内部再进入事件分发时触发 RefCell 借用冲突。
    let callback = HOTKEY_CALLBACK.with(|slot| slot.borrow().as_ref().cloned());
    if let Some(callback) = callback {
        // 闭包 panic 不得穿过 C 边界。
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| callback(hotkey_id.id)));
    }
    NO_ERR
}

// ---- 热键管理器 ----

/// 全局热键注册表；只能在主线程使用。
///
/// 持有原始 Carbon 引用，类型本身既不是 `Send` 也不是 `Sync`；
/// `PhantomData<*mut ()>` 显式表达这一约束。
pub struct HotkeyManager {
    registrations: Vec<(u32, EventHotKeyRef)>,
    _not_send: PhantomData<*mut ()>,
}

impl HotkeyManager {
    pub fn new() -> Self {
        Self {
            registrations: Vec::new(),
            _not_send: PhantomData,
        }
    }

    /// 注册热键；同一 id 重复注册时先注销旧的再重新注册。
    ///
    /// 返回 Carbon `OSStatus`（0 表示成功，常见失败如 `eventHotKeyExistsErr`）。
    pub fn register(&mut self, id: u32, spec: HotkeySpec) -> Result<(), i32> {
        self.unregister(id);

        let hotkey_id = EventHotKeyID {
            signature: HOTKEY_SIGNATURE,
            id,
        };
        let mut hotkey_ref: EventHotKeyRef = std::ptr::null_mut();
        // SAFETY: 参数均为 Carbon 约定的值；target 取应用级事件目标。
        let status = unsafe {
            RegisterEventHotKey(
                spec.key_code,
                spec.modifiers,
                hotkey_id,
                GetApplicationEventTarget(),
                0,
                &mut hotkey_ref,
            )
        };
        if status != NO_ERR {
            return Err(status);
        }
        if hotkey_ref.is_null() {
            // 理论上成功时不会为空，防御性返回错误，避免保存无效引用。
            return Err(PARAM_ERR);
        }
        self.registrations.push((id, hotkey_ref));
        Ok(())
    }

    /// 注销指定 id 的热键；未注册时忽略。
    pub fn unregister(&mut self, id: u32) {
        if let Some(index) = self
            .registrations
            .iter()
            .position(|(registered, _)| *registered == id)
        {
            let (_, hotkey_ref) = self.registrations.swap_remove(index);
            // SAFETY: 引用来自 RegisterEventHotKey 且尚未注销。
            let _ = unsafe { UnregisterEventHotKey(hotkey_ref) };
        }
    }
}

impl Default for HotkeyManager {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for HotkeyManager {
    fn drop(&mut self) {
        for (_, hotkey_ref) in self.registrations.drain(..) {
            // SAFETY: 引用来自 RegisterEventHotKey 且尚未注销。
            let _ = unsafe { UnregisterEventHotKey(hotkey_ref) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_letter_with_modifier_combination() {
        assert_eq!(
            parse("Cmd+Shift+4"),
            Some(HotkeySpec {
                key_code: 0x15,
                modifiers: CMD_KEY | SHIFT_KEY,
            })
        );
        assert_eq!(
            parse("Ctrl+Alt+Shift+Cmd+A"),
            Some(HotkeySpec {
                key_code: 0x00,
                modifiers: CONTROL_KEY | OPTION_KEY | SHIFT_KEY | CMD_KEY,
            })
        );
    }

    #[test]
    fn modifier_names_are_case_insensitive_with_aliases() {
        let expected = HotkeySpec {
            key_code: 0x60,
            modifiers: CONTROL_KEY | OPTION_KEY | SHIFT_KEY | CMD_KEY,
        };
        assert_eq!(parse("control+option+shift+command+f5"), Some(expected));
        assert_eq!(parse("CTRL+OPT+SHIFT+CMD+F5"), Some(expected));
        assert_eq!(
            parse("  Ctrl + Option + Shift + Command + F5  "),
            Some(expected)
        );
    }

    #[test]
    fn duplicate_modifiers_are_or_combined() {
        assert_eq!(
            parse("Cmd+Cmd+Shift+Shift+K"),
            Some(HotkeySpec {
                key_code: 0x28,
                modifiers: CMD_KEY | SHIFT_KEY,
            })
        );
    }

    #[test]
    fn parses_digits_and_arrows() {
        assert_eq!(
            parse("Control+0"),
            Some(HotkeySpec {
                key_code: 0x1D,
                modifiers: CONTROL_KEY,
            })
        );
        assert_eq!(
            parse("Cmd+Left"),
            Some(HotkeySpec {
                key_code: 0x7B,
                modifiers: CMD_KEY,
            })
        );
        assert_eq!(
            parse("Cmd+ArrowRight"),
            Some(HotkeySpec {
                key_code: 0x7C,
                modifiers: CMD_KEY,
            })
        );
        assert_eq!(
            parse("Alt+UpArrow"),
            Some(HotkeySpec {
                key_code: 0x7E,
                modifiers: OPTION_KEY,
            })
        );
        assert_eq!(
            parse("Shift+DownArrow"),
            Some(HotkeySpec {
                key_code: 0x7D,
                modifiers: SHIFT_KEY,
            })
        );
    }

    #[test]
    fn parses_function_keys() {
        assert_eq!(
            parse("F1"),
            Some(HotkeySpec {
                key_code: 0x7A,
                modifiers: 0,
            })
        );
        assert_eq!(
            parse("Cmd+F20"),
            Some(HotkeySpec {
                key_code: 0x5A,
                modifiers: CMD_KEY,
            })
        );
        assert_eq!(
            parse("Cmd+F24"),
            Some(HotkeySpec {
                key_code: 0x5E,
                modifiers: CMD_KEY,
            })
        );
    }

    #[test]
    fn allows_key_without_modifiers() {
        assert_eq!(
            parse("A"),
            Some(HotkeySpec {
                key_code: 0x00,
                modifiers: 0,
            })
        );
    }

    #[test]
    fn rejects_invalid_specs() {
        assert_eq!(parse(""), None);
        assert_eq!(parse("   "), None);
        assert_eq!(parse("Ctrl"), None);
        assert_eq!(parse("Ctrl+Shift"), None);
        assert_eq!(parse("Ctrl+"), None);
        assert_eq!(parse("+A"), None);
        assert_eq!(parse("Ctrl++A"), None);
        assert_eq!(parse("Ctrl+PageUp"), None);
        assert_eq!(parse("Ctrl+A+B"), None);
        assert_eq!(parse("Cmd+F25"), None);
    }

    #[test]
    fn modifier_masks_match_carbon_values() {
        assert_eq!(CMD_KEY, 0x0100);
        assert_eq!(SHIFT_KEY, 0x0200);
        assert_eq!(OPTION_KEY, 0x0800);
        assert_eq!(CONTROL_KEY, 0x1000);
        assert_eq!(
            parse("Cmd+Alt+Shift+Ctrl+K").map(|spec| spec.modifiers),
            Some(0x0100 | 0x0800 | 0x0200 | 0x1000)
        );
    }
}
