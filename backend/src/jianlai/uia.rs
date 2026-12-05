//! Fast batch-cached Windows UIAutomation observer + Semantic Direct Action engine + Event-Driven Cache.
//!
//! Nova Lite Win7 SP1 兼容版：
//! - 零 `windows` / `windows-core` / `combase.dll` 依赖：直接通过 `windows-sys 0.60`（`ole32.dll` + `oleaut32.dll`）
//!   调用标准 UIA 3.0 COM vtable。
//! - 优先实例化 `CLSID_CUIAutomation8` / `IUIAutomation2`（Win8+ 支持连接/事务超时），在 Windows 7 SP1 上
//!   自动回退到原生 `CLSID_CUIAutomation` / `IUIAutomation`（UIA 3.0 核心接口完全一致，超时由工作线程 deadline +
//!   `DetachedGuard` 兜底）。
//! - 通过 `crate::win32_capture::DpiGuard::enter_physical()` 动态设置线程 DPI（Win7 不导入 `SetThreadDpiAwarenessContext`）。
//! - 保留全部核心能力：批量缓存树遍历、单趟 `HasKeyboardFocus` 焦点采集、Electron `WM_GETOBJECT` 唤醒、
//!   Wave B1 语义直调（Invoke / Value / Toggle / SelectionItem / Scroll / ExpandCollapse）、Wave C2 焦点事件驱动 TTL 缓存。
#![allow(non_upper_case_globals)]

use std::{
    collections::{HashMap, VecDeque},
    ffi::c_void,
    ptr::{null, null_mut},
    sync::{
        atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering},
        mpsc, Arc, LazyLock, Mutex,
    },
    time::{Duration, Instant},
};
use windows_sys::{
    core::{BSTR, GUID, HRESULT},
    Win32::{
        Foundation::{HWND, POINT, RECT, SysAllocStringLen, SysFreeString, SysStringLen},
        System::{
            Com::{
                CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER,
                COINIT_MULTITHREADED, SAFEARRAY,
            },
            Ole::{
                SafeArrayAccessData, SafeArrayDestroy, SafeArrayGetLBound, SafeArrayGetUBound,
                SafeArrayUnaccessData,
            },
            Variant::{VariantClear, VARIANT, VT_ARRAY, VT_BOOL, VT_BSTR, VT_I4, VT_R8},
        },
    },
};

// ───────────────────── UIA 3.0 COM GUIDs, Constants & Thin RAII Wrappers ─────────────────────

const fn guid(v: u128) -> GUID {
    GUID {
        data1: (v >> 96) as u32,
        data2: ((v >> 80) & 0xFFFF) as u16,
        data3: ((v >> 64) & 0xFFFF) as u16,
        data4: (v as u64).to_be_bytes(),
    }
}

fn guid_eq(a: &GUID, b: &GUID) -> bool {
    a.data1 == b.data1 && a.data2 == b.data2 && a.data3 == b.data3 && a.data4 == b.data4
}

// CLSIDs
const CLSID_CUIAutomation: GUID = guid(0xff48dba4_60ef_4201_aa87_54103eef594e); // Win7 SP1 native UIA 3.0
const CLSID_CUIAutomation8: GUID = guid(0xe22ad333_b25f_460c_83d0_0581107395c9); // Win8+ UIA 3.0

// IIDs
const IID_IUnknown: GUID = guid(0x00000000_0000_0000_c000_000000000046);
const IID_IUIAutomation: GUID = guid(0x30cbe57d_d9d0_452a_ab13_7ac5ac4825ee);
const IID_IUIAutomation2: GUID = guid(0x34723aff_0c9d_49d0_9896_7ab52df8cd8a);
const IID_IUIAutomationFocusChangedEventHandler: GUID = guid(0xc270f6b5_5c69_4290_9745_7a7f97169468);
const IID_IUIAutomationInvokePattern: GUID = guid(0xfb377fbe_8ea6_46d5_9c73_6499642d3059);
const IID_IUIAutomationValuePattern: GUID = guid(0xa94cd8b1_0844_4cd6_9d2d_640537ab39e9);
const IID_IUIAutomationTogglePattern: GUID = guid(0x94cf8058_9b8d_4ab9_8bfd_4cd0a33c8c70);
const IID_IUIAutomationSelectionItemPattern: GUID = guid(0xa8efa66a_0fda_421a_9194_38021f3578ea);
const IID_IUIAutomationScrollPattern: GUID = guid(0x88f4d42a_e881_459d_a77c_73bbbb7e02dc);
const IID_IUIAutomationExpandCollapsePattern: GUID = guid(0x619be086_1f4e_4ee4_bafa_210128738730);

const S_OK: HRESULT = 0;
const E_NOINTERFACE: HRESULT = 0x8000_4002u32 as i32;
const E_POINTER: HRESULT = 0x8000_4003u32 as i32;

// Strongly-typed ControlType wrapper preserving `.0` field compatibility with `jianlai.rs`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct UiaControlTypeId(pub i32);

// ControlType IDs (UIA 3.0 Win7+)
const UIA_ButtonControlTypeId: UiaControlTypeId = UiaControlTypeId(50000);
const UIA_CalendarControlTypeId: UiaControlTypeId = UiaControlTypeId(50001);
const UIA_CheckBoxControlTypeId: UiaControlTypeId = UiaControlTypeId(50002);
const UIA_ComboBoxControlTypeId: UiaControlTypeId = UiaControlTypeId(50003);
const UIA_EditControlTypeId: UiaControlTypeId = UiaControlTypeId(50004);
const UIA_HyperlinkControlTypeId: UiaControlTypeId = UiaControlTypeId(50005);
const UIA_ListItemControlTypeId: UiaControlTypeId = UiaControlTypeId(50007);
const UIA_ListControlTypeId: UiaControlTypeId = UiaControlTypeId(50008);
const UIA_MenuControlTypeId: UiaControlTypeId = UiaControlTypeId(50009);
const UIA_MenuBarControlTypeId: UiaControlTypeId = UiaControlTypeId(50010);
const UIA_MenuItemControlTypeId: UiaControlTypeId = UiaControlTypeId(50011);
const UIA_RadioButtonControlTypeId: UiaControlTypeId = UiaControlTypeId(50013);
const UIA_SliderControlTypeId: UiaControlTypeId = UiaControlTypeId(50015);
const UIA_SpinnerControlTypeId: UiaControlTypeId = UiaControlTypeId(50016);
const UIA_StatusBarControlTypeId: UiaControlTypeId = UiaControlTypeId(50017);
const UIA_TabControlTypeId: UiaControlTypeId = UiaControlTypeId(50018);
const UIA_TabItemControlTypeId: UiaControlTypeId = UiaControlTypeId(50019);
const UIA_ToolBarControlTypeId: UiaControlTypeId = UiaControlTypeId(50021);
const UIA_TreeControlTypeId: UiaControlTypeId = UiaControlTypeId(50023);
const UIA_TreeItemControlTypeId: UiaControlTypeId = UiaControlTypeId(50024);
const UIA_CustomControlTypeId: UiaControlTypeId = UiaControlTypeId(50025);
const UIA_GroupControlTypeId: UiaControlTypeId = UiaControlTypeId(50026);
const UIA_DataGridControlTypeId: UiaControlTypeId = UiaControlTypeId(50028);
const UIA_DataItemControlTypeId: UiaControlTypeId = UiaControlTypeId(50029);
const UIA_DocumentControlTypeId: UiaControlTypeId = UiaControlTypeId(50030);
const UIA_SplitButtonControlTypeId: UiaControlTypeId = UiaControlTypeId(50031);
const UIA_WindowControlTypeId: UiaControlTypeId = UiaControlTypeId(50032);
const UIA_PaneControlTypeId: UiaControlTypeId = UiaControlTypeId(50033);
const UIA_HeaderControlTypeId: UiaControlTypeId = UiaControlTypeId(50034);
const UIA_TableControlTypeId: UiaControlTypeId = UiaControlTypeId(50036);
const UIA_TitleBarControlTypeId: UiaControlTypeId = UiaControlTypeId(50037);

// Property IDs (UIA 3.0 Win7+)
const UIA_RuntimeIdPropertyId: i32 = 30000;
const UIA_BoundingRectanglePropertyId: i32 = 30001;
const UIA_ControlTypePropertyId: i32 = 30003;
const UIA_LocalizedControlTypePropertyId: i32 = 30004;
const UIA_NamePropertyId: i32 = 30005;
const UIA_HasKeyboardFocusPropertyId: i32 = 30008;
const UIA_IsKeyboardFocusablePropertyId: i32 = 30009;
const UIA_IsEnabledPropertyId: i32 = 30010;
const UIA_AutomationIdPropertyId: i32 = 30011;
const UIA_HelpTextPropertyId: i32 = 30013;
const UIA_IsPasswordPropertyId: i32 = 30019;
const UIA_IsOffscreenPropertyId: i32 = 30022;
const UIA_IsExpandCollapsePatternAvailablePropertyId: i32 = 30028;
const UIA_IsInvokePatternAvailablePropertyId: i32 = 30031;
const UIA_IsScrollPatternAvailablePropertyId: i32 = 30034;
const UIA_IsSelectionItemPatternAvailablePropertyId: i32 = 30036;
const UIA_IsTogglePatternAvailablePropertyId: i32 = 30041;
const UIA_IsValuePatternAvailablePropertyId: i32 = 30043;
const UIA_ValueValuePropertyId: i32 = 30045;
const UIA_ValueIsReadOnlyPropertyId: i32 = 30046;
const UIA_ScrollVerticalScrollPercentPropertyId: i32 = 30055;
const UIA_ScrollVerticalViewSizePropertyId: i32 = 30056;
const UIA_ScrollVerticallyScrollablePropertyId: i32 = 30058;
const UIA_SelectionItemIsSelectedPropertyId: i32 = 30079;
const UIA_ToggleToggleStatePropertyId: i32 = 30086;

// Pattern IDs (UIA 3.0 Win7+)
const UIA_InvokePatternId: i32 = 10000;
const UIA_ValuePatternId: i32 = 10002;
const UIA_ScrollPatternId: i32 = 10004;
const UIA_ExpandCollapsePatternId: i32 = 10005;
const UIA_SelectionItemPatternId: i32 = 10010;
const UIA_TogglePatternId: i32 = 10015;

// TreeScope, ScrollAmount, ExpandCollapseState enums
const TreeScope_Children: i32 = 2;
const TreeScope_Descendants: i32 = 4;
const ScrollAmount_LargeDecrement: i32 = 0;
const ScrollAmount_SmallDecrement: i32 = 1;
const ScrollAmount_NoAmount: i32 = 2;
const ScrollAmount_LargeIncrement: i32 = 3;
const ScrollAmount_SmallIncrement: i32 = 4;
const ExpandCollapseState_Expanded: i32 = 1;

/// Minimal RAII COM pointer (`IUnknown`-derived): `Clone` calls `AddRef`, `Drop` calls `Release`.
struct ComPtr(*mut c_void);

impl ComPtr {
    #[inline]
    unsafe fn from_raw(ptr: *mut c_void) -> Option<Self> {
        (!ptr.is_null()).then_some(Self(ptr))
    }

    #[inline]
    fn as_raw(&self) -> *mut c_void {
        self.0
    }

    #[inline]
    unsafe fn vtbl_slot(&self, index: usize) -> *const c_void {
        let vtbl = *(self.0 as *const *const *const c_void);
        *vtbl.add(index)
    }
}

impl Clone for ComPtr {
    fn clone(&self) -> Self {
        unsafe {
            let add_ref: unsafe extern "system" fn(*mut c_void) -> u32 =
                std::mem::transmute(self.vtbl_slot(1));
            add_ref(self.0);
        }
        Self(self.0)
    }
}

impl Drop for ComPtr {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let release: unsafe extern "system" fn(*mut c_void) -> u32 =
                    std::mem::transmute(self.vtbl_slot(2));
                release(self.0);
            }
        }
    }
}

/// RAII wrapper for COM `VARIANT` (`VariantClear` on `Drop`).
struct VariantGuard(VARIANT);

impl VariantGuard {
    unsafe fn empty() -> Self {
        Self(std::mem::zeroed())
    }

    unsafe fn from_str(s: &str) -> Self {
        let wide: Vec<u16> = s.encode_utf16().collect();
        let bstr = SysAllocStringLen(wide.as_ptr(), wide.len() as u32);
        let mut v: VARIANT = std::mem::zeroed();
        v.Anonymous.Anonymous.vt = VT_BSTR;
        v.Anonymous.Anonymous.Anonymous.bstrVal = bstr;
        Self(v)
    }
}

impl Drop for VariantGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = VariantClear(&mut self.0);
        }
    }
}

/// RAII wrapper for COM `BSTR` (`SysFreeString` on `Drop`).
struct BstrGuard(BSTR);

impl BstrGuard {
    unsafe fn from_str(s: &str) -> Self {
        let wide: Vec<u16> = s.encode_utf16().collect();
        Self(SysAllocStringLen(wide.as_ptr(), wide.len() as u32))
    }

    fn as_raw(&self) -> BSTR {
        self.0
    }
}

impl Drop for BstrGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { SysFreeString(self.0) };
        }
    }
}

unsafe fn bstr_to_string_and_free(bstr: BSTR) -> String {
    if bstr.is_null() {
        return String::new();
    }
    let len = SysStringLen(bstr) as usize;
    let slice = std::slice::from_raw_parts(bstr, len);
    let out = String::from_utf16_lossy(slice);
    SysFreeString(bstr);
    out
}

unsafe fn bstr_to_string_borrowed(bstr: BSTR) -> String {
    if bstr.is_null() {
        return String::new();
    }
    let len = SysStringLen(bstr) as usize;
    let slice = std::slice::from_raw_parts(bstr, len);
    String::from_utf16_lossy(slice)
}

#[inline]
fn hr_ok(hr: HRESULT) -> Result<(), HRESULT> {
    if hr >= 0 {
        Ok(())
    } else {
        Err(hr)
    }
}

// ───────────────────── Typed Thin COM Interface Wrappers ─────────────────────

struct UiaAutomation {
    ptr: ComPtr,
    has_v2: bool,
}

impl UiaAutomation {
    unsafe fn create() -> Result<Self, String> {
        // Win8+ path: CUIAutomation8 + IUIAutomation2 (supports connection/transaction timeouts).
        let mut raw: *mut c_void = null_mut();
        let hr8 = CoCreateInstance(
            &CLSID_CUIAutomation8,
            null_mut(),
            CLSCTX_INPROC_SERVER,
            &IID_IUIAutomation2,
            &mut raw,
        );
        if hr8 >= 0 {
            if let Some(ptr) = ComPtr::from_raw(raw) {
                return Ok(Self { ptr, has_v2: true });
            }
        }
        // Windows 7 SP1 native UIA 3.0 fallback: CUIAutomation + IUIAutomation.
        let mut raw7: *mut c_void = null_mut();
        let hr7 = CoCreateInstance(
            &CLSID_CUIAutomation,
            null_mut(),
            CLSCTX_INPROC_SERVER,
            &IID_IUIAutomation,
            &mut raw7,
        );
        if hr7 >= 0 {
            if let Some(ptr) = ComPtr::from_raw(raw7) {
                return Ok(Self { ptr, has_v2: false });
            }
        }
        Err(format!(
            "UIAutomation 不可用（CUIAutomation8=0x{:08x}, CUIAutomation=0x{:08x}）",
            hr8 as u32, hr7 as u32
        ))
    }

    unsafe fn set_timeouts(&self, ms: u32) {
        if !self.has_v2 {
            return;
        }
        let set_conn: unsafe extern "system" fn(*mut c_void, u32) -> HRESULT =
            std::mem::transmute(self.ptr.vtbl_slot(61));
        let set_tx: unsafe extern "system" fn(*mut c_void, u32) -> HRESULT =
            std::mem::transmute(self.ptr.vtbl_slot(63));
        let _ = set_conn(self.ptr.as_raw(), ms);
        let _ = set_tx(self.ptr.as_raw(), ms);
    }

    unsafe fn element_from_handle(&self, hwnd: HWND) -> Result<UiaElement, HRESULT> {
        let f: unsafe extern "system" fn(*mut c_void, HWND, *mut *mut c_void) -> HRESULT =
            std::mem::transmute(self.ptr.vtbl_slot(6));
        let mut out = null_mut();
        hr_ok(f(self.ptr.as_raw(), hwnd, &mut out))?;
        ComPtr::from_raw(out).map(UiaElement).ok_or(E_POINTER)
    }

    unsafe fn element_from_point(&self, pt: POINT) -> Result<UiaElement, HRESULT> {
        let f: unsafe extern "system" fn(*mut c_void, POINT, *mut *mut c_void) -> HRESULT =
            std::mem::transmute(self.ptr.vtbl_slot(7));
        let mut out = null_mut();
        hr_ok(f(self.ptr.as_raw(), pt, &mut out))?;
        ComPtr::from_raw(out).map(UiaElement).ok_or(E_POINTER)
    }

    unsafe fn element_from_handle_build_cache(
        &self,
        hwnd: HWND,
        cache: &UiaCacheRequest,
    ) -> Result<UiaElement, HRESULT> {
        let f: unsafe extern "system" fn(
            *mut c_void,
            HWND,
            *mut c_void,
            *mut *mut c_void,
        ) -> HRESULT = std::mem::transmute(self.ptr.vtbl_slot(10));
        let mut out = null_mut();
        hr_ok(f(self.ptr.as_raw(), hwnd, cache.0.as_raw(), &mut out))?;
        ComPtr::from_raw(out).map(UiaElement).ok_or(E_POINTER)
    }

    unsafe fn get_focused_element_build_cache(
        &self,
        cache: &UiaCacheRequest,
    ) -> Result<UiaElement, HRESULT> {
        let f: unsafe extern "system" fn(*mut c_void, *mut c_void, *mut *mut c_void) -> HRESULT =
            std::mem::transmute(self.ptr.vtbl_slot(12));
        let mut out = null_mut();
        hr_ok(f(self.ptr.as_raw(), cache.0.as_raw(), &mut out))?;
        ComPtr::from_raw(out).map(UiaElement).ok_or(E_POINTER)
    }

    unsafe fn control_view_walker(&self) -> Result<UiaTreeWalker, HRESULT> {
        let f: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT =
            std::mem::transmute(self.ptr.vtbl_slot(14));
        let mut out = null_mut();
        hr_ok(f(self.ptr.as_raw(), &mut out))?;
        ComPtr::from_raw(out).map(UiaTreeWalker).ok_or(E_POINTER)
    }

    unsafe fn control_view_condition(&self) -> Result<UiaCondition, HRESULT> {
        let f: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT =
            std::mem::transmute(self.ptr.vtbl_slot(18));
        let mut out = null_mut();
        hr_ok(f(self.ptr.as_raw(), &mut out))?;
        ComPtr::from_raw(out).map(UiaCondition).ok_or(E_POINTER)
    }

    unsafe fn create_cache_request(&self) -> Result<UiaCacheRequest, HRESULT> {
        let f: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT =
            std::mem::transmute(self.ptr.vtbl_slot(20));
        let mut out = null_mut();
        hr_ok(f(self.ptr.as_raw(), &mut out))?;
        ComPtr::from_raw(out).map(UiaCacheRequest).ok_or(E_POINTER)
    }

    unsafe fn create_property_condition(
        &self,
        prop_id: i32,
        val: &VariantGuard,
    ) -> Result<UiaCondition, HRESULT> {
        let f: unsafe extern "system" fn(
            *mut c_void,
            i32,
            VARIANT,
            *mut *mut c_void,
        ) -> HRESULT = std::mem::transmute(self.ptr.vtbl_slot(23));
        let mut out = null_mut();
        // `CreatePropertyCondition` takes an `[in]` VARIANT by value; caller retains ownership via `VariantGuard`.
        hr_ok(f(self.ptr.as_raw(), prop_id, val.0, &mut out))?;
        ComPtr::from_raw(out).map(UiaCondition).ok_or(E_POINTER)
    }

    unsafe fn add_focus_changed_event_handler(&self, handler: &ComPtr) -> Result<(), HRESULT> {
        let f: unsafe extern "system" fn(*mut c_void, *mut c_void, *mut c_void) -> HRESULT =
            std::mem::transmute(self.ptr.vtbl_slot(39));
        hr_ok(f(self.ptr.as_raw(), null_mut(), handler.as_raw()))
    }

    unsafe fn remove_focus_changed_event_handler(&self, handler: &ComPtr) -> Result<(), HRESULT> {
        let f: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HRESULT =
            std::mem::transmute(self.ptr.vtbl_slot(40));
        hr_ok(f(self.ptr.as_raw(), handler.as_raw()))
    }
}

struct UiaCacheRequest(ComPtr);

impl UiaCacheRequest {
    unsafe fn add_property(&self, prop_id: i32) -> Result<(), HRESULT> {
        let f: unsafe extern "system" fn(*mut c_void, i32) -> HRESULT =
            std::mem::transmute(self.0.vtbl_slot(3));
        hr_ok(f(self.0.as_raw(), prop_id))
    }
}

struct UiaCondition(ComPtr);

struct UiaTreeWalker(ComPtr);

impl UiaTreeWalker {
    unsafe fn get_parent_element(&self, el: &UiaElement) -> Result<UiaElement, HRESULT> {
        let f: unsafe extern "system" fn(*mut c_void, *mut c_void, *mut *mut c_void) -> HRESULT =
            std::mem::transmute(self.0.vtbl_slot(3));
        let mut out = null_mut();
        hr_ok(f(self.0.as_raw(), el.0.as_raw(), &mut out))?;
        ComPtr::from_raw(out).map(UiaElement).ok_or(E_POINTER)
    }
}

struct UiaElementArray(ComPtr);

impl UiaElementArray {
    unsafe fn length(&self) -> Result<i32, HRESULT> {
        let f: unsafe extern "system" fn(*mut c_void, *mut i32) -> HRESULT =
            std::mem::transmute(self.0.vtbl_slot(3));
        let mut len = 0i32;
        hr_ok(f(self.0.as_raw(), &mut len))?;
        Ok(len)
    }

    unsafe fn get_element(&self, index: i32) -> Result<UiaElement, HRESULT> {
        let f: unsafe extern "system" fn(*mut c_void, i32, *mut *mut c_void) -> HRESULT =
            std::mem::transmute(self.0.vtbl_slot(4));
        let mut out = null_mut();
        hr_ok(f(self.0.as_raw(), index, &mut out))?;
        ComPtr::from_raw(out).map(UiaElement).ok_or(E_POINTER)
    }
}

#[derive(Clone)]
struct UiaElement(ComPtr);

impl UiaElement {
    unsafe fn get_runtime_id(&self) -> Result<*mut SAFEARRAY, HRESULT> {
        let f: unsafe extern "system" fn(*mut c_void, *mut *mut SAFEARRAY) -> HRESULT =
            std::mem::transmute(self.0.vtbl_slot(4));
        let mut psa: *mut SAFEARRAY = null_mut();
        hr_ok(f(self.0.as_raw(), &mut psa))?;
        Ok(psa)
    }

    unsafe fn find_first(
        &self,
        scope: i32,
        cond: &UiaCondition,
    ) -> Result<Option<UiaElement>, HRESULT> {
        let f: unsafe extern "system" fn(
            *mut c_void,
            i32,
            *mut c_void,
            *mut *mut c_void,
        ) -> HRESULT = std::mem::transmute(self.0.vtbl_slot(5));
        let mut out = null_mut();
        hr_ok(f(self.0.as_raw(), scope, cond.0.as_raw(), &mut out))?;
        Ok(ComPtr::from_raw(out).map(UiaElement))
    }

    unsafe fn find_all_build_cache(
        &self,
        scope: i32,
        cond: &UiaCondition,
        cache: &UiaCacheRequest,
    ) -> Result<UiaElementArray, HRESULT> {
        let f: unsafe extern "system" fn(
            *mut c_void,
            i32,
            *mut c_void,
            *mut c_void,
            *mut *mut c_void,
        ) -> HRESULT = std::mem::transmute(self.0.vtbl_slot(8));
        let mut out = null_mut();
        hr_ok(f(
            self.0.as_raw(),
            scope,
            cond.0.as_raw(),
            cache.0.as_raw(),
            &mut out,
        ))?;
        ComPtr::from_raw(out).map(UiaElementArray).ok_or(E_POINTER)
    }

    unsafe fn get_cached_property_value(&self, prop_id: i32) -> Result<VariantGuard, HRESULT> {
        let f: unsafe extern "system" fn(*mut c_void, i32, *mut VARIANT) -> HRESULT =
            std::mem::transmute(self.0.vtbl_slot(12));
        let mut var = VariantGuard::empty();
        hr_ok(f(self.0.as_raw(), prop_id, &mut var.0))?;
        Ok(var)
    }

    unsafe fn get_current_pattern_as(&self, pattern_id: i32, iid: &GUID) -> Result<ComPtr, HRESULT> {
        let f: unsafe extern "system" fn(
            *mut c_void,
            i32,
            *const GUID,
            *mut *mut c_void,
        ) -> HRESULT = std::mem::transmute(self.0.vtbl_slot(14));
        let mut out = null_mut();
        hr_ok(f(self.0.as_raw(), pattern_id, iid, &mut out))?;
        ComPtr::from_raw(out).ok_or(E_POINTER)
    }

    unsafe fn current_control_type(&self) -> Result<UiaControlTypeId, HRESULT> {
        let f: unsafe extern "system" fn(*mut c_void, *mut i32) -> HRESULT =
            std::mem::transmute(self.0.vtbl_slot(21));
        let mut v = 0i32;
        hr_ok(f(self.0.as_raw(), &mut v))?;
        Ok(UiaControlTypeId(v))
    }

    unsafe fn current_name(&self) -> Result<String, HRESULT> {
        let f: unsafe extern "system" fn(*mut c_void, *mut BSTR) -> HRESULT =
            std::mem::transmute(self.0.vtbl_slot(23));
        let mut b: BSTR = null_mut();
        hr_ok(f(self.0.as_raw(), &mut b))?;
        Ok(bstr_to_string_and_free(b))
    }

    unsafe fn current_is_enabled(&self) -> Result<bool, HRESULT> {
        let f: unsafe extern "system" fn(*mut c_void, *mut i32) -> HRESULT =
            std::mem::transmute(self.0.vtbl_slot(28));
        let mut b = 0i32;
        hr_ok(f(self.0.as_raw(), &mut b))?;
        Ok(b != 0)
    }

    unsafe fn current_automation_id(&self) -> Result<String, HRESULT> {
        let f: unsafe extern "system" fn(*mut c_void, *mut BSTR) -> HRESULT =
            std::mem::transmute(self.0.vtbl_slot(29));
        let mut b: BSTR = null_mut();
        hr_ok(f(self.0.as_raw(), &mut b))?;
        Ok(bstr_to_string_and_free(b))
    }

    unsafe fn cached_control_type(&self) -> Result<UiaControlTypeId, HRESULT> {
        let f: unsafe extern "system" fn(*mut c_void, *mut i32) -> HRESULT =
            std::mem::transmute(self.0.vtbl_slot(53));
        let mut v = 0i32;
        hr_ok(f(self.0.as_raw(), &mut v))?;
        Ok(UiaControlTypeId(v))
    }

    unsafe fn cached_localized_control_type(&self) -> Result<String, HRESULT> {
        let f: unsafe extern "system" fn(*mut c_void, *mut BSTR) -> HRESULT =
            std::mem::transmute(self.0.vtbl_slot(54));
        let mut b: BSTR = null_mut();
        hr_ok(f(self.0.as_raw(), &mut b))?;
        Ok(bstr_to_string_and_free(b))
    }

    unsafe fn cached_name(&self) -> Result<String, HRESULT> {
        let f: unsafe extern "system" fn(*mut c_void, *mut BSTR) -> HRESULT =
            std::mem::transmute(self.0.vtbl_slot(55));
        let mut b: BSTR = null_mut();
        hr_ok(f(self.0.as_raw(), &mut b))?;
        Ok(bstr_to_string_and_free(b))
    }

    unsafe fn cached_has_keyboard_focus(&self) -> Result<bool, HRESULT> {
        let f: unsafe extern "system" fn(*mut c_void, *mut i32) -> HRESULT =
            std::mem::transmute(self.0.vtbl_slot(58));
        let mut b = 0i32;
        hr_ok(f(self.0.as_raw(), &mut b))?;
        Ok(b != 0)
    }

    unsafe fn cached_is_keyboard_focusable(&self) -> Result<bool, HRESULT> {
        let f: unsafe extern "system" fn(*mut c_void, *mut i32) -> HRESULT =
            std::mem::transmute(self.0.vtbl_slot(59));
        let mut b = 0i32;
        hr_ok(f(self.0.as_raw(), &mut b))?;
        Ok(b != 0)
    }

    unsafe fn cached_is_enabled(&self) -> Result<bool, HRESULT> {
        let f: unsafe extern "system" fn(*mut c_void, *mut i32) -> HRESULT =
            std::mem::transmute(self.0.vtbl_slot(60));
        let mut b = 0i32;
        hr_ok(f(self.0.as_raw(), &mut b))?;
        Ok(b != 0)
    }

    unsafe fn cached_automation_id(&self) -> Result<String, HRESULT> {
        let f: unsafe extern "system" fn(*mut c_void, *mut BSTR) -> HRESULT =
            std::mem::transmute(self.0.vtbl_slot(61));
        let mut b: BSTR = null_mut();
        hr_ok(f(self.0.as_raw(), &mut b))?;
        Ok(bstr_to_string_and_free(b))
    }

    unsafe fn cached_is_password(&self) -> Result<bool, HRESULT> {
        let f: unsafe extern "system" fn(*mut c_void, *mut i32) -> HRESULT =
            std::mem::transmute(self.0.vtbl_slot(67));
        let mut b = 0i32;
        hr_ok(f(self.0.as_raw(), &mut b))?;
        Ok(b != 0)
    }

    unsafe fn cached_is_offscreen(&self) -> Result<bool, HRESULT> {
        let f: unsafe extern "system" fn(*mut c_void, *mut i32) -> HRESULT =
            std::mem::transmute(self.0.vtbl_slot(70));
        let mut b = 0i32;
        hr_ok(f(self.0.as_raw(), &mut b))?;
        Ok(b != 0)
    }

    unsafe fn cached_bounding_rectangle(&self) -> Result<RECT, HRESULT> {
        let f: unsafe extern "system" fn(*mut c_void, *mut RECT) -> HRESULT =
            std::mem::transmute(self.0.vtbl_slot(75));
        let mut r: RECT = std::mem::zeroed();
        hr_ok(f(self.0.as_raw(), &mut r))?;
        Ok(r)
    }
}

struct InvokePattern(ComPtr);
impl InvokePattern {
    unsafe fn invoke(&self) -> Result<(), HRESULT> {
        let f: unsafe extern "system" fn(*mut c_void) -> HRESULT =
            std::mem::transmute(self.0.vtbl_slot(3));
        hr_ok(f(self.0.as_raw()))
    }
}

struct ValuePattern(ComPtr);
impl ValuePattern {
    unsafe fn set_value(&self, text: &str) -> Result<(), HRESULT> {
        let b = BstrGuard::from_str(text);
        let f: unsafe extern "system" fn(*mut c_void, BSTR) -> HRESULT =
            std::mem::transmute(self.0.vtbl_slot(3));
        hr_ok(f(self.0.as_raw(), b.as_raw()))
    }

    unsafe fn current_value(&self) -> Result<String, HRESULT> {
        let f: unsafe extern "system" fn(*mut c_void, *mut BSTR) -> HRESULT =
            std::mem::transmute(self.0.vtbl_slot(4));
        let mut b: BSTR = null_mut();
        hr_ok(f(self.0.as_raw(), &mut b))?;
        Ok(bstr_to_string_and_free(b))
    }

    unsafe fn current_is_read_only(&self) -> Result<bool, HRESULT> {
        let f: unsafe extern "system" fn(*mut c_void, *mut i32) -> HRESULT =
            std::mem::transmute(self.0.vtbl_slot(5));
        let mut b = 0i32;
        hr_ok(f(self.0.as_raw(), &mut b))?;
        Ok(b != 0)
    }
}

struct TogglePattern(ComPtr);
impl TogglePattern {
    unsafe fn toggle(&self) -> Result<(), HRESULT> {
        let f: unsafe extern "system" fn(*mut c_void) -> HRESULT =
            std::mem::transmute(self.0.vtbl_slot(3));
        hr_ok(f(self.0.as_raw()))
    }

    unsafe fn current_toggle_state(&self) -> Result<i32, HRESULT> {
        let f: unsafe extern "system" fn(*mut c_void, *mut i32) -> HRESULT =
            std::mem::transmute(self.0.vtbl_slot(4));
        let mut s = 0i32;
        hr_ok(f(self.0.as_raw(), &mut s))?;
        Ok(s)
    }
}

struct SelectionItemPattern(ComPtr);
impl SelectionItemPattern {
    unsafe fn select(&self) -> Result<(), HRESULT> {
        let f: unsafe extern "system" fn(*mut c_void) -> HRESULT =
            std::mem::transmute(self.0.vtbl_slot(3));
        hr_ok(f(self.0.as_raw()))
    }

    unsafe fn current_is_selected(&self) -> Result<bool, HRESULT> {
        let f: unsafe extern "system" fn(*mut c_void, *mut i32) -> HRESULT =
            std::mem::transmute(self.0.vtbl_slot(6));
        let mut b = 0i32;
        hr_ok(f(self.0.as_raw(), &mut b))?;
        Ok(b != 0)
    }
}

struct ScrollPattern(ComPtr);
impl ScrollPattern {
    unsafe fn scroll(&self, h_amt: i32, v_amt: i32) -> Result<(), HRESULT> {
        let f: unsafe extern "system" fn(*mut c_void, i32, i32) -> HRESULT =
            std::mem::transmute(self.0.vtbl_slot(3));
        hr_ok(f(self.0.as_raw(), h_amt, v_amt))
    }

    unsafe fn current_horizontal_scroll_percent(&self) -> Result<f64, HRESULT> {
        let f: unsafe extern "system" fn(*mut c_void, *mut f64) -> HRESULT =
            std::mem::transmute(self.0.vtbl_slot(5));
        let mut v = 0.0f64;
        hr_ok(f(self.0.as_raw(), &mut v))?;
        Ok(v)
    }

    unsafe fn current_vertical_scroll_percent(&self) -> Result<f64, HRESULT> {
        let f: unsafe extern "system" fn(*mut c_void, *mut f64) -> HRESULT =
            std::mem::transmute(self.0.vtbl_slot(6));
        let mut v = 0.0f64;
        hr_ok(f(self.0.as_raw(), &mut v))?;
        Ok(v)
    }
}

struct ExpandCollapsePattern(ComPtr);
impl ExpandCollapsePattern {
    unsafe fn expand(&self) -> Result<(), HRESULT> {
        let f: unsafe extern "system" fn(*mut c_void) -> HRESULT =
            std::mem::transmute(self.0.vtbl_slot(3));
        hr_ok(f(self.0.as_raw()))
    }

    unsafe fn collapse(&self) -> Result<(), HRESULT> {
        let f: unsafe extern "system" fn(*mut c_void) -> HRESULT =
            std::mem::transmute(self.0.vtbl_slot(4));
        hr_ok(f(self.0.as_raw()))
    }

    unsafe fn current_expand_collapse_state(&self) -> Result<i32, HRESULT> {
        let f: unsafe extern "system" fn(*mut c_void, *mut i32) -> HRESULT =
            std::mem::transmute(self.0.vtbl_slot(5));
        let mut s = 0i32;
        hr_ok(f(self.0.as_raw(), &mut s))?;
        Ok(s)
    }
}

// ───────────────────── Handwritten COM IUIAutomationFocusChangedEventHandler ─────────────────────

#[repr(C)]
struct FocusHandlerVtbl {
    query_interface: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
    handle_focus_changed: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HRESULT,
}

#[repr(C)]
struct FocusHandlerObj {
    vtbl: *const FocusHandlerVtbl,
    ref_count: AtomicU32,
}

static FOCUS_HANDLER_VTBL: FocusHandlerVtbl = FocusHandlerVtbl {
    query_interface: focus_handler_qi,
    add_ref: focus_handler_add_ref,
    release: focus_handler_release,
    handle_focus_changed: focus_handler_on_event,
};

unsafe extern "system" fn focus_handler_qi(
    this: *mut c_void,
    riid: *const GUID,
    ppv: *mut *mut c_void,
) -> HRESULT {
    if ppv.is_null() {
        return E_POINTER;
    }
    if riid.is_null() {
        *ppv = null_mut();
        return E_NOINTERFACE;
    }
    let iid = &*riid;
    if guid_eq(iid, &IID_IUnknown) || guid_eq(iid, &IID_IUIAutomationFocusChangedEventHandler) {
        focus_handler_add_ref(this);
        *ppv = this;
        S_OK
    } else {
        *ppv = null_mut();
        E_NOINTERFACE
    }
}

unsafe extern "system" fn focus_handler_add_ref(this: *mut c_void) -> u32 {
    let obj = &*(this as *const FocusHandlerObj);
    obj.ref_count.fetch_add(1, Ordering::Relaxed) + 1
}

unsafe extern "system" fn focus_handler_release(this: *mut c_void) -> u32 {
    let obj = &*(this as *const FocusHandlerObj);
    let prev = obj.ref_count.fetch_sub(1, Ordering::AcqRel);
    if prev == 1 {
        drop(Box::from_raw(this as *mut FocusHandlerObj));
    }
    prev - 1
}

unsafe extern "system" fn focus_handler_on_event(
    _this: *mut c_void,
    _sender: *mut c_void,
) -> HRESULT {
    FOCUS_EVENT_VERSION.fetch_add(1, Ordering::Release);
    S_OK
}

fn create_focus_handler() -> ComPtr {
    let raw = Box::into_raw(Box::new(FocusHandlerObj {
        vtbl: &FOCUS_HANDLER_VTBL,
        ref_count: AtomicU32::new(1),
    })) as *mut c_void;
    ComPtr(raw)
}

// ───────────────────── Public Data Types & Constants ─────────────────────

const DEFAULT_DEADLINE: Duration = Duration::from_millis(750);
const FAST_DEADLINE: Duration = Duration::from_millis(150);
const FOCUS_DEADLINE: Duration = Duration::from_millis(85);
const SEMANTIC_DEADLINE: Duration = Duration::from_millis(250);
const WORKER_READY_TIMEOUT: Duration = Duration::from_millis(300);
const VISIT_LIMIT: usize = 900;
const FAST_VISIT_LIMIT: usize = 480;
const FAST_MAX_DEPTH: usize = 9;
const FAST_REPETITIVE_SIBLING_CAP: usize = 24;
const MAX_LEAKED_WORKERS: usize = 4;
const TREE_CACHE_TTL: Duration = Duration::from_millis(1200);
const TREE_CACHE_MAX_ENTRIES: usize = 8;

/// Bitflags for cached UIA Pattern availability (fetched in 0 extra RPCs during batch walk).
pub(super) const PAT_INVOKE: u8 = 1 << 0;
pub(super) const PAT_VALUE: u8 = 1 << 1;
pub(super) const PAT_TOGGLE: u8 = 1 << 2;
pub(super) const PAT_SELECT: u8 = 1 << 3;
pub(super) const PAT_SCROLL: u8 = 1 << 4;
pub(super) const PAT_EXPAND: u8 = 1 << 5;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct FocusedInfo {
    pub role: String,
    pub name: String,
    pub value: Option<String>,
    pub editable: bool,
    pub is_top_level_window: bool,
}

#[derive(Clone, Debug)]
pub(super) struct Item {
    pub kind: UiaControlTypeId,
    pub role: String,
    pub name: String,
    pub automation_id: String,
    /// Physical screen pixels: `(left, top, width, height)`.
    pub rect: (i32, i32, i32, i32),
    pub depth: usize,
    pub disabled: bool,
    pub editable: bool,
    pub checked: Option<bool>,
    pub value: Option<String>,
    /// `(vertical_scroll_percent 0..=100, vertical_view_size_percent 0..=100)` when vertically scrollable.
    pub scroll: Option<(f64, f64)>,
    pub in_overlay: bool,
    /// Cached UIA RuntimeId (`Vec<i32>`) for fast O(1)/bounded re-lookup in Semantic Direct Action.
    pub runtime_id: Vec<i32>,
    /// Bitmask of `PAT_*` availability cached during the batch traversal.
    pub patterns: u8,
}

#[derive(Clone, Debug)]
pub(super) struct OverlayInfo {
    pub kind: &'static str,
    /// Physical screen pixels: `(left, top, width, height)`.
    pub rect: (i32, i32, i32, i32),
    pub has_confirm: bool,
    /// Safe blank point inside the parent window outside `rect`, in physical screen pixels.
    pub outside_point: Option<(i32, i32)>,
}

#[derive(Clone, Debug)]
pub(super) struct ScrollInfo {
    /// Physical screen pixels: `(left, top, width, height)`.
    pub rect: (i32, i32, i32, i32),
    pub percent: f64,
    pub view_size: f64,
}

#[derive(Clone, Debug)]
pub(super) struct Report {
    pub items: Vec<Item>,
    pub overlay: Option<OverlayInfo>,
    pub scroll: Option<ScrollInfo>,
    /// Cached focused element discovered during the same BFS walk (zero extra RPCs).
    pub focused: Option<FocusedInfo>,
    pub truncated: bool,
    /// First truncation reason: `deadline` / `visitLimit` / `itemLimit` / `queryFailed`.
    pub truncated_by: Option<&'static str>,
    pub visited: usize,
    pub elapsed_ms: u128,
}

impl Report {
    fn mark_truncated(&mut self, reason: &'static str) {
        self.truncated = true;
        self.truncated_by.get_or_insert(reason);
    }
}

/// Request descriptor for Wave B1 Semantic Direct Action.
#[derive(Clone, Debug)]
pub(super) struct SemanticTarget {
    pub hwnd: u32,
    pub runtime_id: Vec<i32>,
    pub name: String,
    pub automation_id: String,
    pub screen_pt: (i32, i32),
    pub patterns: u8,
}

#[derive(Clone, Debug)]
pub(super) enum SemanticOp {
    Click,
    Toggle,
    Select,
    SetValue { text: String, clear: bool },
    Scroll { delta: i32, horizontal: bool },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum SemanticOutcome {
    Applied { method: &'static str, detail: String },
    Fallback(String),
}

// ───────────────────── Wave C2: Event-driven + TTL UIA tree cache ─────────────────────

static FOCUS_EVENT_VERSION: AtomicU64 = AtomicU64::new(1);
static MANUAL_CACHE_EPOCH: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, PartialEq, Eq, Hash)]
struct TreeCacheKey {
    hwnd: u32,
    depth: usize,
    max_items: usize,
    filter: Option<String>,
    interactive_only: bool,
}

#[derive(Clone)]
struct CachedTree {
    win_sig: (i32, i32, u32, u32, u64),
    focus_ver: u64,
    manual_epoch: u64,
    cached_at: Instant,
    report: Report,
}

static TREE_CACHE: LazyLock<Mutex<HashMap<TreeCacheKey, CachedTree>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Invalidates cached UIA trees immediately after any desktop action or window activation.
pub(super) fn invalidate_cache() {
    MANUAL_CACHE_EPOCH.fetch_add(1, Ordering::AcqRel);
}

fn title_hash(s: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    s.hash(&mut h);
    h.finish()
}

fn current_window_sig(hwnd: u32) -> Option<(i32, i32, u32, u32, u64)> {
    let info = super::privilege::window_info(hwnd)?;
    if info.minimized {
        return None;
    }
    Some((
        info.rect.0,
        info.rect.1,
        info.rect.2,
        info.rect.3,
        title_hash(&info.title),
    ))
}

fn cache_entry_valid(
    entry: &CachedTree,
    win_sig: (i32, i32, u32, u32, u64),
    focus_ver: u64,
    manual_epoch: u64,
    now: Instant,
) -> bool {
    entry.win_sig == win_sig
        && entry.focus_ver == focus_ver
        && entry.manual_epoch == manual_epoch
        && now.saturating_duration_since(entry.cached_at) < TREE_CACHE_TTL
}

/// Full explicit control-tree query (`jianlai_view(screenshot: false)` or custom depth/filter).
pub(super) fn collect(
    hwnd: u32,
    depth: usize,
    max_items: usize,
    filter: Option<&str>,
) -> Result<Report, String> {
    start_query(hwnd, depth, max_items, filter, DEFAULT_DEADLINE, VISIT_LIMIT, false)?.wait()
}

/// Fast bounded control-tree query attached automatically to screenshots for `[1][2]` SoM badges.
/// Hard-capped at 150ms so slow/self-drawn apps never stall screenshot delivery.
#[cfg(test)]
pub(super) fn collect_fast(hwnd: u32, max_items: usize, filter: Option<&str>) -> Result<Report, String> {
    start_fast(hwnd, max_items, filter)?.wait()
}

pub(super) fn start_fast(hwnd: u32, max_items: usize, filter: Option<&str>) -> Result<PendingQuery, String> {
    start_query(hwnd, FAST_MAX_DEPTH, max_items, filter, FAST_DEADLINE, FAST_VISIT_LIMIT, true)
}

type Tools = (
    UiaAutomation,
    UiaCacheRequest,
    UiaTreeWalker,
    UiaCondition,
    Option<ComPtr>,
);
type Job = Box<dyn FnOnce(&Tools) + Send>;

struct WorkerSlot {
    sender: Option<mpsc::SyncSender<Job>>,
    in_flight_done: Option<Arc<AtomicBool>>,
    in_flight_until: Option<Instant>,
    /// Tracks active detached workers; decremented automatically via `DetachedGuard::drop` when threads finish.
    leaked_workers: Option<Arc<AtomicUsize>>,
}

static WORKER: Mutex<WorkerSlot> = Mutex::new(WorkerSlot {
    sender: None,
    in_flight_done: None,
    in_flight_until: None,
    leaked_workers: None,
});

fn leaked_counter(slot: &mut WorkerSlot) -> Arc<AtomicUsize> {
    slot.leaked_workers
        .get_or_insert_with(|| Arc::new(AtomicUsize::new(0)))
        .clone()
}

fn lock_worker() -> std::sync::MutexGuard<'static, WorkerSlot> {
    WORKER.lock().unwrap_or_else(|p| p.into_inner())
}

struct DetachedGuard {
    detached: Arc<AtomicBool>,
    leaked: Arc<AtomicUsize>,
}

impl Drop for DetachedGuard {
    fn drop(&mut self) {
        if self.detached.load(Ordering::Acquire) {
            let _ = self
                .leaked
                .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| Some(n.saturating_sub(1)));
        }
    }
}

struct WorkerHandle {
    sender: mpsc::SyncSender<Job>,
    detached_flag: Arc<AtomicBool>,
}

static WORKER_DETACHED: Mutex<Option<Arc<AtomicBool>>> = Mutex::new(None);

fn spawn_worker(leaked: Arc<AtomicUsize>) -> Result<WorkerHandle, String> {
    // Capacity 1 + ready handshake eliminates the `sync_channel(0)` first-call busy race.
    let (send, jobs) = mpsc::sync_channel::<Job>(1);
    let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<(), String>>(1);
    let detached_flag = Arc::new(AtomicBool::new(false));
    let thread_detached = Arc::clone(&detached_flag);
    std::thread::Builder::new()
        .name("nova-uia".into())
        .spawn(move || unsafe {
            let _guard = DetachedGuard {
                detached: thread_detached,
                leaked,
            };
            // Dynamically sets PMv2 DPI on Win10+ and falls back to Win7 process DPI awareness.
            let _dpi = crate::win32_capture::DpiGuard::enter_physical();
            if CoInitializeEx(null(), COINIT_MULTITHREADED as u32) < 0 {
                let _ = ready_tx.send(Err("UIA COM 初始化失败".into()));
                return;
            }
            match make_tools() {
                Ok(tools) => {
                    let _ = ready_tx.send(Ok(()));
                    for job in jobs {
                        job(&tools);
                    }
                    if let Some(ref handler) = tools.4 {
                        let _ = tools.0.remove_focus_changed_event_handler(handler);
                    }
                    drop(tools);
                }
                Err(e) => {
                    let _ = ready_tx.send(Err(e));
                }
            }
            CoUninitialize();
        })
        .map_err(|e| format!("启动 UIA 线程失败：{e}"))?;

    match ready_rx.recv_timeout(WORKER_READY_TIMEOUT) {
        Ok(Ok(())) => Ok(WorkerHandle {
            sender: send,
            detached_flag,
        }),
        Ok(Err(e)) => Err(e),
        Err(_) => {
            // Initialization still in progress; cap=1 channel can safely queue the first job immediately.
            Ok(WorkerHandle {
                sender: send,
                detached_flag,
            })
        }
    }
}

fn mark_current_worker_detached(leaked: &Arc<AtomicUsize>) {
    let mut det = WORKER_DETACHED.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(flag) = det.take() {
        if !flag.swap(true, Ordering::AcqRel) {
            leaked.fetch_add(1, Ordering::AcqRel);
        }
    }
}

fn dispatch_worker_job(job: Job, until: Instant) -> Result<Arc<AtomicBool>, String> {
    let done = Arc::new(AtomicBool::new(false));
    let done_flag = Arc::clone(&done);
    let wrapped: Job = Box::new(move |tools| {
        job(tools);
        done_flag.store(true, Ordering::Release);
    });
    let mut slot = lock_worker();
    let leaked = leaked_counter(&mut slot);

    let prev_hung = slot
        .in_flight_done
        .as_ref()
        .is_some_and(|d| !d.load(Ordering::Acquire))
        && slot
            .in_flight_until
            .is_some_and(|deadline| Instant::now() > deadline);
    if prev_hung && leaked.load(Ordering::Acquire) < MAX_LEAKED_WORKERS {
        slot.sender = None;
        slot.in_flight_done = None;
        slot.in_flight_until = None;
        mark_current_worker_detached(&leaked);
    }
    if slot.sender.is_none() {
        let handle = spawn_worker(Arc::clone(&leaked))?;
        *WORKER_DETACHED.lock().unwrap_or_else(|p| p.into_inner()) = Some(handle.detached_flag);
        slot.sender = Some(handle.sender);
    }
    match slot.sender.as_ref().unwrap().try_send(wrapped) {
        Ok(()) => {
            slot.in_flight_done = Some(Arc::clone(&done));
            slot.in_flight_until = Some(until);
            Ok(done)
        }
        Err(mpsc::TrySendError::Full(rejected_job)) => {
            let expired = slot
                .in_flight_until
                .is_some_and(|deadline| Instant::now() > deadline);
            if expired && leaked.load(Ordering::Acquire) < MAX_LEAKED_WORKERS {
                mark_current_worker_detached(&leaked);
                let handle = spawn_worker(Arc::clone(&leaked))?;
                *WORKER_DETACHED.lock().unwrap_or_else(|p| p.into_inner()) =
                    Some(handle.detached_flag);
                slot.sender = Some(handle.sender);
                if slot.sender.as_ref().unwrap().try_send(rejected_job).is_ok() {
                    slot.in_flight_done = Some(Arc::clone(&done));
                    slot.in_flight_until = Some(until);
                    return Ok(done);
                }
            }
            Err("UIA 查询线程正忙（可能被无响应应用短暂阻塞）".into())
        }
        Err(mpsc::TrySendError::Disconnected(rejected_job)) => {
            *WORKER_DETACHED.lock().unwrap_or_else(|p| p.into_inner()) = None;
            let handle = spawn_worker(Arc::clone(&leaked))?;
            *WORKER_DETACHED.lock().unwrap_or_else(|p| p.into_inner()) = Some(handle.detached_flag);
            slot.sender = Some(handle.sender);
            match slot.sender.as_ref().unwrap().try_send(rejected_job) {
                Ok(()) => {
                    slot.in_flight_done = Some(Arc::clone(&done));
                    slot.in_flight_until = Some(until);
                    Ok(done)
                }
                Err(_) => {
                    slot.sender = None;
                    Err("UIA 线程已退出".into())
                }
            }
        }
    }
}

pub(super) enum PendingQuery {
    Cached(Report),
    Async(mpsc::Receiver<Result<Report, String>>, Instant),
}

impl PendingQuery {
    pub(super) fn wait(self) -> Result<Report, String> {
        match self {
            PendingQuery::Cached(rep) => Ok(rep),
            PendingQuery::Async(rx, until) => {
                let timeout = until.saturating_duration_since(Instant::now());
                rx.recv_timeout(timeout)
                    .map_err(|e| format!("UIA 查询超时未完成：{e}"))?
            }
        }
    }
}

/// Reads the currently focused UIA element (fallback only when no post-action UIA report ran).
pub(super) fn focused_element() -> Option<FocusedInfo> {
    let until = Instant::now() + FOCUS_DEADLINE;
    let (tx, rx) = mpsc::channel();
    let job: Job = Box::new(move |(automation, cache, _, _, _)| {
        if Instant::now() >= until {
            return;
        }
        let info = unsafe { query_focused(automation, cache) };
        let _ = tx.send(info);
    });
    if dispatch_worker_job(job, until).is_err() {
        return None;
    }
    rx.recv_timeout(until.saturating_duration_since(Instant::now()))
        .ok()
        .flatten()
}

unsafe fn focused_info_from_cached(node: &UiaElement) -> FocusedInfo {
    let kind = node.cached_control_type().unwrap_or(UiaControlTypeId(0));
    let role = node.cached_localized_control_type().unwrap_or_default();
    let mut name = node
        .cached_name()
        .map(|v| v.trim().to_string())
        .unwrap_or_default();
    if name.is_empty() {
        if let Some(help) = node
            .get_cached_property_value(UIA_HelpTextPropertyId)
            .ok()
            .and_then(|v| var_str(&v.0))
        {
            name = help;
        }
    }
    let enabled = node.cached_is_enabled().unwrap_or(true);
    let is_pwd = node.cached_is_password().unwrap_or(false);
    let read_only = node
        .get_cached_property_value(UIA_ValueIsReadOnlyPropertyId)
        .ok()
        .and_then(|v| var_bool(&v.0))
        .unwrap_or(false);
    let editable = enabled
        && !read_only
        && matches!(
            kind,
            UIA_EditControlTypeId | UIA_ComboBoxControlTypeId | UIA_DocumentControlTypeId
        );
    let value = node
        .get_cached_property_value(UIA_ValueValuePropertyId)
        .ok()
        .and_then(|v| var_str(&v.0))
        .map(|s| if is_pwd { "***".to_string() } else { s });
    let is_top_level_window = kind == UIA_WindowControlTypeId
        || role.eq_ignore_ascii_case("window")
        || role == "窗口";
    FocusedInfo {
        role,
        name: name.chars().take(100).collect(),
        value,
        editable,
        is_top_level_window,
    }
}

unsafe fn query_focused(
    automation: &UiaAutomation,
    cache: &UiaCacheRequest,
) -> Option<FocusedInfo> {
    automation.set_timeouts(FOCUS_DEADLINE.as_millis() as u32);
    let node = automation.get_focused_element_build_cache(cache).ok()?;
    Some(focused_info_from_cached(&node))
}

fn start_query(
    hwnd: u32,
    depth: usize,
    max_items: usize,
    filter: Option<&str>,
    deadline: Duration,
    visit_limit: usize,
    interactive_only: bool,
) -> Result<PendingQuery, String> {
    let filter_owned = filter.map(str::to_owned);
    let cache_key = TreeCacheKey {
        hwnd,
        depth,
        max_items,
        filter: filter_owned.clone(),
        interactive_only,
    };
    let win_sig = current_window_sig(hwnd);
    let focus_ver = FOCUS_EVENT_VERSION.load(Ordering::Acquire);
    let manual_epoch = MANUAL_CACHE_EPOCH.load(Ordering::Acquire);
    if let Some(sig) = win_sig {
        let cache = TREE_CACHE.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(entry) = cache.get(&cache_key) {
            if cache_entry_valid(entry, sig, focus_ver, manual_epoch, Instant::now()) {
                let mut reused = entry.report.clone();
                reused.elapsed_ms = 0;
                return Ok(PendingQuery::Cached(reused));
            }
        }
    }

    // Wake lazy Chromium / Electron accessibility trees once per window before querying UIA.
    super::privilege::wake_electron_accessibility(hwnd);

    let until = Instant::now() + deadline + Duration::from_millis(120);
    let (tx, rx) = mpsc::channel();
    let job: Job = Box::new(move |tools| {
        let remaining = until.saturating_duration_since(Instant::now());
        if !remaining.is_zero() {
            let res = query(
                tools,
                hwnd,
                depth,
                max_items,
                filter_owned.as_deref(),
                deadline.min(remaining),
                visit_limit,
                interactive_only,
            );
            if let (Ok(ref rep), Some(sig)) = (&res, win_sig) {
                if rep.truncated_by != Some("queryFailed") {
                    let mut cache = TREE_CACHE.lock().unwrap_or_else(|p| p.into_inner());
                    if cache.len() >= TREE_CACHE_MAX_ENTRIES {
                        cache.clear();
                    }
                    cache.insert(
                        cache_key,
                        CachedTree {
                            win_sig: sig,
                            focus_ver,
                            manual_epoch,
                            cached_at: Instant::now(),
                            report: rep.clone(),
                        },
                    );
                }
            }
            let _ = tx.send(res);
        }
    });
    dispatch_worker_job(job, until)?;
    Ok(PendingQuery::Async(rx, until))
}

// ───────────────────── Wave B1: Semantic Direct Action Engine ─────────────────────

/// Pure planner deciding whether a semantic UIA pattern can handle `op` on a control with `patterns`.
pub(super) fn semantic_pattern_supported(patterns: u8, op: &SemanticOp) -> bool {
    match op {
        SemanticOp::Click => (patterns & (PAT_INVOKE | PAT_TOGGLE | PAT_SELECT | PAT_EXPAND)) != 0,
        SemanticOp::Toggle => (patterns & PAT_TOGGLE) != 0,
        SemanticOp::Select => (patterns & PAT_SELECT) != 0,
        SemanticOp::SetValue { .. } => (patterns & PAT_VALUE) != 0,
        SemanticOp::Scroll { .. } => (patterns & PAT_SCROLL) != 0,
    }
}

/// Attempts a 250ms-bounded UIA Semantic Direct Action with readback verification.
/// Never moves the cursor, never steals focus, never touches the clipboard.
/// Returns `SemanticOutcome::Fallback(reason)` whenever the control does not truly support the
/// pattern or readback verification shows no state change, so `mode="auto"` falls back seamlessly.
pub(super) fn perform_semantic_action(
    target: SemanticTarget,
    op: SemanticOp,
) -> SemanticOutcome {
    if !semantic_pattern_supported(target.patterns, &op) {
        return SemanticOutcome::Fallback("控件未声明对应 UIA Pattern".into());
    }
    invalidate_cache();
    let until = Instant::now() + SEMANTIC_DEADLINE;
    let (tx, rx) = mpsc::channel();
    let job: Job = Box::new(move |tools| {
        if Instant::now() >= until {
            let _ = tx.send(SemanticOutcome::Fallback("语义动作排程超时".into()));
            return;
        }
        let outcome = unsafe { execute_semantic_on_worker(tools, &target, &op, until) };
        let _ = tx.send(outcome);
    });
    if let Err(e) = dispatch_worker_job(job, until) {
        return SemanticOutcome::Fallback(e);
    }
    rx.recv_timeout(until.saturating_duration_since(Instant::now()))
        .unwrap_or_else(|_| SemanticOutcome::Fallback("UIA 语义直调超时（250ms）".into()))
}

unsafe fn element_runtime_id(el: &UiaElement) -> Vec<i32> {
    let Ok(psa) = el.get_runtime_id() else {
        return Vec::new();
    };
    if psa.is_null() {
        return Vec::new();
    }
    let out = read_i32_safearray(psa);
    let _ = SafeArrayDestroy(psa);
    out
}

unsafe fn read_i32_safearray(psa: *const SAFEARRAY) -> Vec<i32> {
    if psa.is_null() {
        return Vec::new();
    }
    let (mut lb, mut ub) = (0i32, -1i32);
    if SafeArrayGetLBound(psa, 1, &mut lb) < 0 || SafeArrayGetUBound(psa, 1, &mut ub) < 0 {
        return Vec::new();
    }
    if ub < lb || (ub - lb) > 64 {
        return Vec::new();
    }
    let len = (ub - lb + 1) as usize;
    let mut data: *mut c_void = null_mut();
    if SafeArrayAccessData(psa, &mut data) < 0 || data.is_null() {
        return Vec::new();
    }
    let slice = std::slice::from_raw_parts(data.cast::<i32>(), len);
    let vec = slice.to_vec();
    let _ = SafeArrayUnaccessData(psa);
    vec
}

unsafe fn var_runtime_id(v: &VARIANT) -> Vec<i32> {
    let vt = v.Anonymous.Anonymous.vt;
    if vt == (VT_ARRAY | VT_I4) {
        let psa = v.Anonymous.Anonymous.Anonymous.parray;
        read_i32_safearray(psa)
    } else {
        Vec::new()
    }
}

unsafe fn locate_semantic_element(
    (automation, cache, walker, control_cond, _): &Tools,
    target: &SemanticTarget,
    until: Instant,
) -> Option<UiaElement> {
    let matches_target = |el: &UiaElement| -> bool {
        if !target.runtime_id.is_empty() && element_runtime_id(el) == target.runtime_id {
            return true;
        }
        let name = el.current_name().unwrap_or_default();
        let aid = el.current_automation_id().unwrap_or_default();
        (!target.automation_id.is_empty() && aid == target.automation_id)
            || (!target.name.is_empty() && name.trim() == target.name)
    };

    // Fast path (~1-3ms): probe element directly under screen_pt (and up to 2 parents).
    if let Ok(mut el) = automation.element_from_point(POINT {
        x: target.screen_pt.0,
        y: target.screen_pt.1,
    }) {
        for _ in 0..3 {
            if matches_target(&el) {
                return Some(el);
            }
            match walker.get_parent_element(&el) {
                Ok(parent) => el = parent,
                Err(_) => break,
            }
        }
    }

    if Instant::now() >= until || target.hwnd == 0 {
        return None;
    }

    // Occlusion-resistant path: locate inside `target.hwnd` by AutomationId or bounded RuntimeId walk.
    let root = automation
        .element_from_handle(target.hwnd as usize as HWND)
        .ok()?;
    if !target.automation_id.is_empty() {
        let val = VariantGuard::from_str(&target.automation_id);
        if let Ok(cond) = automation.create_property_condition(UIA_AutomationIdPropertyId, &val) {
            if let Ok(Some(found)) = root.find_first(TreeScope_Descendants, &cond) {
                if target.runtime_id.is_empty() || element_runtime_id(&found) == target.runtime_id {
                    return Some(found);
                }
            }
        }
    }
    if !target.runtime_id.is_empty() {
        let mut queue = VecDeque::new();
        queue.push_back((root, 0usize));
        let mut visited = 0usize;
        while let Some((node, depth)) = queue.pop_front() {
            visited += 1;
            if visited > 220 || Instant::now() >= until {
                break;
            }
            if depth > 0 {
                let rid = node
                    .get_cached_property_value(UIA_RuntimeIdPropertyId)
                    .ok()
                    .map(|v| var_runtime_id(&v.0))
                    .unwrap_or_default();
                if rid == target.runtime_id {
                    return Some(node);
                }
            }
            if depth >= 8 {
                continue;
            }
            if let Ok(children) = node.find_all_build_cache(TreeScope_Children, control_cond, cache)
            {
                let len = children.length().unwrap_or(0).clamp(0, 64);
                for idx in 0..len {
                    if let Ok(child) = children.get_element(idx) {
                        queue.push_back((child, depth + 1));
                    }
                }
            }
        }
    }
    None
}

unsafe fn execute_semantic_on_worker(
    tools: &Tools,
    target: &SemanticTarget,
    op: &SemanticOp,
    until: Instant,
) -> SemanticOutcome {
    let automation = &tools.0;
    automation.set_timeouts(180);

    let Some(el) = locate_semantic_element(tools, target, until) else {
        return SemanticOutcome::Fallback("未定位到目标 UIA 控件节点".into());
    };
    if el.current_is_enabled().map(|b| !b).unwrap_or(false) {
        return SemanticOutcome::Fallback("目标控件处于禁用状态".into());
    }

    match op {
        SemanticOp::Toggle => {
            let Ok(raw) = el.get_current_pattern_as(UIA_TogglePatternId, &IID_IUIAutomationTogglePattern) else {
                return SemanticOutcome::Fallback("控件不支持 TogglePattern".into());
            };
            let pat = TogglePattern(raw);
            let before = pat.current_toggle_state().ok();
            if let Err(hr) = pat.toggle() {
                return SemanticOutcome::Fallback(format!("TogglePattern 调用失败：0x{:08x}", hr as u32));
            }
            let after = pat.current_toggle_state().ok();
            if before.is_some() && after == before {
                return SemanticOutcome::Fallback("TogglePattern 回读状态未变化".into());
            }
            SemanticOutcome::Applied {
                method: "uia:TogglePattern",
                detail: format!("toggleState={after:?}"),
            }
        }
        SemanticOp::Select => {
            let Ok(raw) = el.get_current_pattern_as(
                UIA_SelectionItemPatternId,
                &IID_IUIAutomationSelectionItemPattern,
            ) else {
                return SemanticOutcome::Fallback("控件不支持 SelectionItemPattern".into());
            };
            let pat = SelectionItemPattern(raw);
            if let Err(hr) = pat.select() {
                return SemanticOutcome::Fallback(format!(
                    "SelectionItemPattern 调用失败：0x{:08x}",
                    hr as u32
                ));
            }
            let selected = pat.current_is_selected().unwrap_or(false);
            if !selected {
                return SemanticOutcome::Fallback("SelectionItemPattern 回读未选中".into());
            }
            SemanticOutcome::Applied {
                method: "uia:SelectionItemPattern",
                detail: "selected=true".into(),
            }
        }
        SemanticOp::SetValue { text, clear } => {
            let Ok(raw) = el.get_current_pattern_as(UIA_ValuePatternId, &IID_IUIAutomationValuePattern) else {
                return SemanticOutcome::Fallback("控件不支持 ValuePattern".into());
            };
            let pat = ValuePattern(raw);
            if pat.current_is_read_only().unwrap_or(true) {
                return SemanticOutcome::Fallback("ValuePattern 为只读".into());
            }
            let existing = pat.current_value().unwrap_or_default();
            let desired = if *clear || existing.is_empty() {
                text.clone()
            } else {
                format!("{existing}{text}")
            };
            if let Err(hr) = pat.set_value(&desired) {
                return SemanticOutcome::Fallback(format!(
                    "ValuePattern::SetValue 失败：0x{:08x}",
                    hr as u32
                ));
            }
            let readback = pat.current_value().unwrap_or_default();
            if readback != desired {
                return SemanticOutcome::Fallback(
                    "ValuePattern 回读值不匹配（可能为假支持控件）".into(),
                );
            }
            SemanticOutcome::Applied {
                method: "uia:ValuePattern",
                detail: format!("len={}", desired.chars().count()),
            }
        }
        SemanticOp::Scroll { delta, horizontal } => {
            let Ok(raw) = el.get_current_pattern_as(UIA_ScrollPatternId, &IID_IUIAutomationScrollPattern) else {
                return SemanticOutcome::Fallback("控件不支持 ScrollPattern".into());
            };
            let pat = ScrollPattern(raw);
            let before = if *horizontal {
                pat.current_horizontal_scroll_percent().ok()
            } else {
                pat.current_vertical_scroll_percent().ok()
            };
            let steps = delta.unsigned_abs().clamp(1, 10);
            let amt = if *delta > 0 {
                if steps >= 5 {
                    ScrollAmount_LargeIncrement
                } else {
                    ScrollAmount_SmallIncrement
                }
            } else if steps >= 5 {
                ScrollAmount_LargeDecrement
            } else {
                ScrollAmount_SmallDecrement
            };
            let repeat = if steps >= 5 { (steps / 5).max(1) } else { steps };
            let (h_amt, v_amt) = if *horizontal {
                (amt, ScrollAmount_NoAmount)
            } else {
                (ScrollAmount_NoAmount, amt)
            };
            for _ in 0..repeat {
                if let Err(hr) = pat.scroll(h_amt, v_amt) {
                    return SemanticOutcome::Fallback(format!(
                        "ScrollPattern 调用失败：0x{:08x}",
                        hr as u32
                    ));
                }
            }
            let after = if *horizontal {
                pat.current_horizontal_scroll_percent().ok()
            } else {
                pat.current_vertical_scroll_percent().ok()
            };
            if let (Some(b), Some(a)) = (before, after) {
                if (a - b).abs() < 0.05 && a > 0.5 && a < 99.5 {
                    return SemanticOutcome::Fallback("ScrollPattern 回读滚动百分比未变化".into());
                }
            }
            SemanticOutcome::Applied {
                method: "uia:ScrollPattern",
                detail: format!("percent={after:?}"),
            }
        }
        SemanticOp::Click => {
            // Priority: Toggle (for CheckBox) -> Select (for Radio/Tab) -> Invoke -> ExpandCollapse.
            let kind = el.current_control_type().unwrap_or(UiaControlTypeId(0));
            if kind == UIA_CheckBoxControlTypeId && (target.patterns & PAT_TOGGLE) != 0 {
                if let Ok(raw) = el.get_current_pattern_as(
                    UIA_TogglePatternId,
                    &IID_IUIAutomationTogglePattern,
                ) {
                    let pat = TogglePattern(raw);
                    let before = pat.current_toggle_state().ok();
                    if pat.toggle().is_ok() {
                        let after = pat.current_toggle_state().ok();
                        if before.is_none() || after != before {
                            return SemanticOutcome::Applied {
                                method: "uia:TogglePattern",
                                detail: format!("toggleState={after:?}"),
                            };
                        }
                    }
                }
            }
            if matches!(kind, UIA_RadioButtonControlTypeId | UIA_TabItemControlTypeId)
                && (target.patterns & PAT_SELECT) != 0
            {
                if let Ok(raw) = el.get_current_pattern_as(
                    UIA_SelectionItemPatternId,
                    &IID_IUIAutomationSelectionItemPattern,
                ) {
                    let pat = SelectionItemPattern(raw);
                    if pat.select().is_ok() && pat.current_is_selected().unwrap_or(false) {
                        return SemanticOutcome::Applied {
                            method: "uia:SelectionItemPattern",
                            detail: "selected=true".into(),
                        };
                    }
                }
            }
            if (target.patterns & PAT_INVOKE) != 0 {
                if let Ok(raw) = el.get_current_pattern_as(
                    UIA_InvokePatternId,
                    &IID_IUIAutomationInvokePattern,
                ) {
                    let pat = InvokePattern(raw);
                    if pat.invoke().is_ok() {
                        return SemanticOutcome::Applied {
                            method: "uia:InvokePattern",
                            detail: "invoked".into(),
                        };
                    }
                }
            }
            if (target.patterns & PAT_EXPAND) != 0 {
                if let Ok(raw) = el.get_current_pattern_as(
                    UIA_ExpandCollapsePatternId,
                    &IID_IUIAutomationExpandCollapsePattern,
                ) {
                    let pat = ExpandCollapsePattern(raw);
                    let before = pat.current_expand_collapse_state().ok();
                    let call = if before == Some(ExpandCollapseState_Expanded) {
                        pat.collapse()
                    } else {
                        pat.expand()
                    };
                    if call.is_ok() {
                        let after = pat.current_expand_collapse_state().ok();
                        if before.is_none() || after != before {
                            return SemanticOutcome::Applied {
                                method: "uia:ExpandCollapsePattern",
                                detail: format!("state={after:?}"),
                            };
                        }
                    }
                }
            }
            SemanticOutcome::Fallback("UIA 语义点击未生效，回退物理鼠标点击".into())
        }
    }
}

fn is_interactive_kind(kind: UiaControlTypeId) -> bool {
    matches!(
        kind,
        UIA_ButtonControlTypeId
            | UIA_EditControlTypeId
            | UIA_ComboBoxControlTypeId
            | UIA_CheckBoxControlTypeId
            | UIA_RadioButtonControlTypeId
            | UIA_HyperlinkControlTypeId
            | UIA_MenuItemControlTypeId
            | UIA_TabItemControlTypeId
            | UIA_ListItemControlTypeId
            | UIA_TreeItemControlTypeId
            | UIA_DataItemControlTypeId
            | UIA_SplitButtonControlTypeId
            | UIA_SliderControlTypeId
            | UIA_SpinnerControlTypeId
            | UIA_CalendarControlTypeId
    )
}

fn is_repetitive_kind(kind: UiaControlTypeId) -> bool {
    matches!(
        kind,
        UIA_ListItemControlTypeId | UIA_TreeItemControlTypeId | UIA_DataItemControlTypeId
    )
}

/// Non-list structural containers safe for single-RPC `FindAllBuildCache(TreeScope_Children)`.
/// Includes `UIA_CustomControlTypeId` (heavily used by Electron/Qt/WeChat wrappers) while excluding
/// virtualized lists, trees, tables, grids, documents, and comboboxes.
fn is_non_list_container(kind: UiaControlTypeId) -> bool {
    matches!(
        kind,
        UIA_WindowControlTypeId
            | UIA_PaneControlTypeId
            | UIA_ToolBarControlTypeId
            | UIA_MenuControlTypeId
            | UIA_MenuBarControlTypeId
            | UIA_TabControlTypeId
            | UIA_HeaderControlTypeId
            | UIA_GroupControlTypeId
            | UIA_TitleBarControlTypeId
            | UIA_StatusBarControlTypeId
            | UIA_CustomControlTypeId
    )
}

/// Container types whose own `IsOffscreen=true` must NOT blindly prune visible descendants
/// (common in Electron/Chromium, Qt, WPF, WeChat wrapper panes/groups/documents).
fn is_container_kind(kind: UiaControlTypeId) -> bool {
    is_non_list_container(kind)
        || matches!(
            kind,
            UIA_DocumentControlTypeId
                | UIA_ListControlTypeId
                | UIA_TreeControlTypeId
                | UIA_TableControlTypeId
                | UIA_DataGridControlTypeId
                | UIA_ComboBoxControlTypeId
                | UIA_SplitButtonControlTypeId
        )
}

fn rects_intersect_expanded(a: (i32, i32, i32, i32), b: (i32, i32, i32, i32), pad: i32) -> bool {
    if a.2 <= 0 || a.3 <= 0 || b.2 <= 0 || b.3 <= 0 {
        return true;
    }
    let (al, at, ar, ab) = (
        a.0 - pad,
        a.1 - pad,
        a.0.saturating_add(a.2) + pad,
        a.1.saturating_add(a.3) + pad,
    );
    let (bl, bt, br, bb) = (b.0, b.1, b.0.saturating_add(b.2), b.1.saturating_add(b.3));
    al < br && ar > bl && at < bb && ab > bt
}

fn should_prune_offscreen_node(
    is_offscreen: bool,
    kind: UiaControlTypeId,
    rect_opt: Option<(i32, i32, i32, i32)>,
    win_rect: (i32, i32, i32, i32),
) -> bool {
    if !is_offscreen {
        return false;
    }
    if !is_container_kind(kind) {
        return true;
    }
    match rect_opt {
        Some(rect) => !rects_intersect_expanded(win_rect, rect, 32),
        None => false,
    }
}

fn should_break_repetitive_siblings(
    interactive_only: bool,
    has_filter: bool,
    child_kind: UiaControlTypeId,
    repetitive_siblings: &mut usize,
) -> bool {
    if interactive_only && !has_filter && is_repetitive_kind(child_kind) {
        *repetitive_siblings += 1;
        *repetitive_siblings > FAST_REPETITIVE_SIBLING_CAP
    } else {
        false
    }
}

fn is_confirm_name(name: &str) -> bool {
    let low = name.to_lowercase();
    [
        "confirm", "apply", "ok", "okay", "save", "done", "submit", "确定", "确认", "应用", "保存",
        "完成", "提交",
    ]
    .iter()
    .any(|k| low == *k || low.contains(k))
}

unsafe fn var_bool(v: &VARIANT) -> Option<bool> {
    if v.Anonymous.Anonymous.vt == VT_BOOL {
        Some(v.Anonymous.Anonymous.Anonymous.boolVal != 0)
    } else {
        None
    }
}

unsafe fn var_i32(v: &VARIANT) -> Option<i32> {
    if v.Anonymous.Anonymous.vt == VT_I4 {
        Some(v.Anonymous.Anonymous.Anonymous.lVal)
    } else {
        None
    }
}

unsafe fn var_f64(v: &VARIANT) -> Option<f64> {
    if v.Anonymous.Anonymous.vt == VT_R8 {
        Some(v.Anonymous.Anonymous.Anonymous.dblVal)
    } else {
        None
    }
}

unsafe fn var_str(v: &VARIANT) -> Option<String> {
    if v.Anonymous.Anonymous.vt != VT_BSTR {
        return None;
    }
    let s = bstr_to_string_borrowed(v.Anonymous.Anonymous.Anonymous.bstrVal);
    let t = s.trim();
    (!t.is_empty()).then(|| t.chars().take(80).collect())
}

fn rect_contains(outer: (i32, i32, i32, i32), inner: (i32, i32, i32, i32)) -> bool {
    let cx = inner.0 + inner.2 / 2;
    let cy = inner.1 + inner.3 / 2;
    cx >= outer.0 && cx <= outer.0 + outer.2 && cy >= outer.1 && cy <= outer.1 + outer.3
}

fn near_duplicate_item(existing: &Item, candidate: &Item) -> bool {
    let (al, at, aw, ah) = existing.rect;
    let (bl, bt, bw, bh) = candidate.rect;
    let (ar, ab) = (al + aw, at + ah);
    let (br, bb) = (bl + bw, bt + bh);
    let close = (al - bl).abs() <= 3
        && (at - bt).abs() <= 3
        && (ar - br).abs() <= 3
        && (ab - bb).abs() <= 3;
    close && (existing.name == candidate.name || candidate.name.is_empty())
}

fn compute_outside_point(
    win_rect: (i32, i32, i32, i32),
    ov_rect: (i32, i32, i32, i32),
    items: &[Item],
) -> Option<(i32, i32)> {
    let (wl, wt, ww, wh) = win_rect;
    let (wr, wb) = (wl + ww, wt + wh);
    let (ol, ot, ow, oh) = ov_rect;
    let (or, ob) = (ol + ow, ot + oh);
    let candidates = [
        (ol - 28, ot + (oh / 4).min(40)),
        (ol - 28, ot + oh / 2),
        (or + 28, ot + (oh / 4).min(40)),
        (ol + ow / 2, ot - 28),
        (ol + ow / 2, ob + 28),
        (wl + 24, wt + 44),
        (wr - 24, wt + 44),
    ];
    for (x, y) in candidates {
        if x < wl + 8 || x > wr - 8 || y < wt + 36 || y > wb - 8 {
            continue;
        }
        if x >= ol - 6 && x <= or + 6 && y >= ot - 6 && y <= ob + 6 {
            continue;
        }
        let hits_control = items.iter().any(|it| {
            let (l, t, w, h) = it.rect;
            x >= l - 4 && x <= l + w + 4 && y >= t - 4 && y <= t + h + 4
        });
        if !hits_control {
            return Some((x, y));
        }
    }
    None
}

/// Discovers top-level popup menus (`#32768`, `ComboLBox`, `Xaml_WindowedPopupClass`), owned tool windows,
/// and popup dialogs strictly above `target_hwnd` in Win32 Z-order.
fn discover_popup_hwnds(
    target_hwnd: u32,
    win_rect: (i32, i32, i32, i32),
) -> Vec<(u32, &'static str, (i32, i32, i32, i32))> {
    use windows_sys::Win32::{
        Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS},
        UI::WindowsAndMessaging::*,
    };
    let target = target_hwnd as usize as HWND;
    if target.is_null() {
        return Vec::new();
    }
    let mut target_pid = 0u32;
    let win_area = (win_rect.2.max(0) as i64) * (win_rect.3.max(0) as i64);
    let mut out = Vec::new();
    unsafe {
        if GetWindowThreadProcessId(target, &mut target_pid) == 0 || target_pid == 0 {
            return out;
        }
        let mut cur = GetTopWindow(null_mut());
        for _ in 0..64 {
            if cur.is_null() || cur == target {
                break;
            }
            if IsWindowVisible(cur) != 0 && IsIconic(cur) == 0 {
                let mut cloaked = 0u32;
                // Win7 returns E_INVALIDARG for DWMWA_CLOAKED -> treat as not cloaked (0).
                if DwmGetWindowAttribute(cur, DWMWA_CLOAKED as u32, &mut cloaked as *mut _ as _, 4) < 0 {
                    cloaked = 0;
                }
                let mut affinity = 0u32;
                let excluded = GetWindowDisplayAffinity(cur, &mut affinity) != 0
                    && affinity == WDA_EXCLUDEFROMCAPTURE;
                let ex = GetWindowLongW(cur, GWL_EXSTYLE) as u32;
                if cloaked == 0 && !excluded && (ex & WS_EX_TRANSPARENT) == 0 {
                    let mut class_buf = [0u16; 64];
                    let clen = GetClassNameW(cur, class_buf.as_mut_ptr(), class_buf.len() as i32);
                    let class = if clen > 0 {
                        String::from_utf16_lossy(&class_buf[..clen as usize])
                    } else {
                        String::new()
                    };
                    let mut pid = 0u32;
                    GetWindowThreadProcessId(cur, &mut pid);
                    let mut rect: RECT = std::mem::zeroed();
                    let dwm_ok = DwmGetWindowAttribute(
                        cur,
                        DWMWA_EXTENDED_FRAME_BOUNDS as u32,
                        &mut rect as *mut _ as _,
                        std::mem::size_of::<RECT>() as u32,
                    ) >= 0
                        && rect.right > rect.left
                        && rect.bottom > rect.top;
                    let has_rect = dwm_ok || GetWindowRect(cur, &mut rect) != 0;
                    if has_rect {
                        let w = rect.right.saturating_sub(rect.left);
                        let h = rect.bottom.saturating_sub(rect.top);
                        if w >= 40 && h >= 24 {
                            let is_sys_menu = matches!(
                                class.as_str(),
                                "#32768" | "ComboLBox" | "Xaml_WindowedPopupClass" | "PopupHost"
                            );
                            let style = GetWindowLongW(cur, GWL_STYLE) as u32;
                            let owned = GetWindow(cur, GW_OWNER) == target;
                            let area = (w as i64) * (h as i64);
                            let same_proc_popup = pid == target_pid
                                && (owned
                                    || (style & WS_POPUP) != 0
                                    || (win_area > 0 && area < win_area * 92 / 100));
                            if is_sys_menu || same_proc_popup {
                                let kind = if is_sys_menu || class.to_ascii_lowercase().contains("menu") {
                                    "menu"
                                } else {
                                    "dialog"
                                };
                                out.push((cur as usize as u32, kind, (rect.left, rect.top, w, h)));
                            }
                        }
                    }
                }
            }
            cur = GetWindow(cur, GW_HWNDNEXT);
        }
    }
    out
}

unsafe fn make_tools() -> Result<Tools, String> {
    let automation = UiaAutomation::create()?;
    let cache = automation
        .create_cache_request()
        .map_err(|hr| format!("CreateCacheRequest 失败：0x{:08x}", hr as u32))?;
    for prop in [
        UIA_NamePropertyId,
        UIA_AutomationIdPropertyId,
        UIA_HelpTextPropertyId,
        UIA_ControlTypePropertyId,
        UIA_LocalizedControlTypePropertyId,
        UIA_BoundingRectanglePropertyId,
        UIA_IsOffscreenPropertyId,
        UIA_IsEnabledPropertyId,
        UIA_IsPasswordPropertyId,
        UIA_IsKeyboardFocusablePropertyId,
        UIA_HasKeyboardFocusPropertyId,
        UIA_RuntimeIdPropertyId,
        UIA_IsInvokePatternAvailablePropertyId,
        UIA_IsValuePatternAvailablePropertyId,
        UIA_IsTogglePatternAvailablePropertyId,
        UIA_IsSelectionItemPatternAvailablePropertyId,
        UIA_IsScrollPatternAvailablePropertyId,
        UIA_IsExpandCollapsePatternAvailablePropertyId,
        UIA_ValueValuePropertyId,
        UIA_ValueIsReadOnlyPropertyId,
        UIA_ToggleToggleStatePropertyId,
        UIA_SelectionItemIsSelectedPropertyId,
        UIA_ScrollVerticallyScrollablePropertyId,
        UIA_ScrollVerticalScrollPercentPropertyId,
        UIA_ScrollVerticalViewSizePropertyId,
    ] {
        let _ = cache.add_property(prop);
    }

    let walker = automation
        .control_view_walker()
        .map_err(|hr| format!("ControlViewWalker 失败：0x{:08x}", hr as u32))?;
    let control_cond = automation
        .control_view_condition()
        .map_err(|hr| format!("ControlViewCondition 失败：0x{:08x}", hr as u32))?;

    // Wave C2: attach lightweight FocusChanged event handler to bump FOCUS_EVENT_VERSION automatically.
    let handler = create_focus_handler();
    let registered = automation
        .add_focus_changed_event_handler(&handler)
        .ok()
        .map(|()| handler);

    Ok((automation, cache, walker, control_cond, registered))
}

#[allow(clippy::too_many_arguments)]
fn query(
    (automation, cache, walker, control_cond, _): &Tools,
    hwnd: u32,
    depth: usize,
    max_items: usize,
    filter: Option<&str>,
    deadline: Duration,
    visit_limit: usize,
    interactive_only: bool,
) -> Result<Report, String> {
    let started = Instant::now();
    unsafe {
        // Check Win32 visibility/iconic state instead of `root.cached_is_offscreen()` which falsely
        // reports true on some multi-monitor/borderless/DirectUI windows.
        let sys_hwnd = hwnd as usize as HWND;
        if windows_sys::Win32::UI::WindowsAndMessaging::IsIconic(sys_hwnd) != 0
            || windows_sys::Win32::UI::WindowsAndMessaging::IsWindowVisible(sys_hwnd) == 0
        {
            return Err("窗口当前不可见（已最小化或被隐藏），先让它显示在桌面上再观察".into());
        }

        let timeout_ms = if interactive_only {
            deadline.as_millis().clamp(90, 140) as u32
        } else {
            deadline.as_millis().clamp(120, 320) as u32
        };
        automation.set_timeouts(timeout_ms);

        let root = automation
            .element_from_handle_build_cache(sys_hwnd, cache)
            .map_err(|hr| format!("读不到该窗口的控件树：0x{:08x}", hr as u32))?;
        let win_rect = root
            .cached_bounding_rectangle()
            .ok()
            .map(|r| {
                (
                    r.left,
                    r.top,
                    r.right.saturating_sub(r.left),
                    r.bottom.saturating_sub(r.top),
                )
            })
            .unwrap_or((0, 0, 0, 0));

        let filter_low = filter.map(str::to_lowercase);
        let mut report = Report {
            items: Vec::new(),
            overlay: None,
            scroll: None,
            focused: None,
            truncated: false,
            truncated_by: None,
            visited: 0,
            elapsed_ms: 0,
        };
        let mut best_overlay: Option<(&'static str, (i32, i32, i32, i32))> = None;
        let mut best_scroll: Option<(ScrollInfo, i64)> = None;
        let mut popup_rects: Vec<(i32, i32, i32, i32)> = Vec::new();

        // 1. Walk top-level popup menus / dialogs above `hwnd` first.
        for (pop_hwnd, pop_kind, pop_rect) in discover_popup_hwnds(hwnd, win_rect) {
            if let Ok(pop_root) =
                automation.element_from_handle_build_cache(pop_hwnd as usize as HWND, cache)
            {
                let before_len = report.items.len();
                walk_bfs(
                    walker,
                    control_cond,
                    cache,
                    &pop_root,
                    depth.max(4),
                    max_items,
                    filter_low.as_deref(),
                    started,
                    deadline,
                    visit_limit,
                    interactive_only,
                    pop_rect,
                    &[],
                    &mut None,
                    &mut best_scroll,
                    &mut report,
                );
                if report.items.len() > before_len {
                    for item in &mut report.items[before_len..] {
                        item.in_overlay = true;
                    }
                    popup_rects.push(pop_rect);
                    if best_overlay.is_none() {
                        best_overlay = Some((pop_kind, pop_rect));
                    }
                }
            }
            if report.items.len() >= max_items || started.elapsed() > deadline {
                break;
            }
        }

        // 2. Walk main window control tree via iterative BFS.
        if report.items.len() < max_items && started.elapsed() <= deadline {
            walk_bfs(
                walker,
                control_cond,
                cache,
                &root,
                depth,
                max_items,
                filter_low.as_deref(),
                started,
                deadline,
                visit_limit,
                interactive_only,
                win_rect,
                &popup_rects,
                &mut best_overlay,
                &mut best_scroll,
                &mut report,
            );
        }

        // 3. Prioritize overlay controls first and compute outsidePoint.
        if let Some((kind, ov_rect)) = best_overlay {
            let mut has_confirm = false;
            for item in &mut report.items {
                if item.in_overlay || rect_contains(ov_rect, item.rect) {
                    item.in_overlay = true;
                    if !item.disabled
                        && matches!(item.kind, UIA_ButtonControlTypeId | UIA_SplitButtonControlTypeId)
                        && is_confirm_name(&item.name)
                    {
                        has_confirm = true;
                    }
                }
            }
            if report.items.iter().any(|i| i.in_overlay) {
                report.items.sort_by_key(|i| !i.in_overlay);
                let outside_point = compute_outside_point(win_rect, ov_rect, &report.items);
                report.overlay = Some(OverlayInfo {
                    kind,
                    rect: ov_rect,
                    has_confirm,
                    outside_point,
                });
            }
        }
        report.scroll = best_scroll.map(|(s, _)| s);
        report.elapsed_ms = started.elapsed().as_millis();
        Ok(report)
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn walk_bfs(
    walker: &UiaTreeWalker,
    control_cond: &UiaCondition,
    cache: &UiaCacheRequest,
    root: &UiaElement,
    max_depth: usize,
    max_items: usize,
    filter: Option<&str>,
    started: Instant,
    deadline: Duration,
    visit_limit: usize,
    interactive_only: bool,
    win_rect: (i32, i32, i32, i32),
    occluding_popups: &[(i32, i32, i32, i32)],
    best_overlay: &mut Option<(&'static str, (i32, i32, i32, i32))>,
    best_scroll: &mut Option<(ScrollInfo, i64)>,
    report: &mut Report,
) {
    let mut queue = VecDeque::new();
    queue.push_back((root.clone(), 0usize));

    while let Some((node, level)) = queue.pop_front() {
        report.visited += 1;
        if report.visited > visit_limit {
            report.mark_truncated("visitLimit");
            return;
        }
        if started.elapsed() > deadline {
            report.mark_truncated("deadline");
            return;
        }

        // Capture cached `HasKeyboardFocus` in 0 extra RPCs, preferring deeper leaf controls over root window.
        if node.cached_has_keyboard_focus().unwrap_or(false) {
            let info = focused_info_from_cached(&node);
            if report.focused.is_none() || (!info.is_top_level_window && level > 0) {
                report.focused = Some(info);
            }
        }

        let kind = node.cached_control_type().unwrap_or(UiaControlTypeId(0));
        let rect_opt = node.cached_bounding_rectangle().ok().and_then(|r| {
            let (w, h) = (r.right.saturating_sub(r.left), r.bottom.saturating_sub(r.top));
            (w > 0 && h > 0).then_some((r.left, r.top, w, h))
        });
        let is_offscreen = node.cached_is_offscreen().unwrap_or(false);
        if should_prune_offscreen_node(is_offscreen, kind, rect_opt, win_rect) {
            continue;
        }

        if level > 0 && !is_offscreen {
            if let Some(rect) = rect_opt {
                let win_area = (win_rect.2 as i64) * (win_rect.3 as i64);
                let area = (rect.2 as i64) * (rect.3 as i64);
                if rect.2 >= 80 && rect.3 >= 48 && (win_area == 0 || area < win_area * 90 / 100) {
                    if kind == UIA_MenuControlTypeId {
                        *best_overlay = Some(("menu", rect));
                    } else if kind == UIA_WindowControlTypeId && best_overlay.is_none() {
                        *best_overlay = Some(("dialog", rect));
                    }
                }
            }
        }

        let scroll_state = read_scroll(&node);
        if !is_offscreen {
            if let (Some((pct, view_size)), Some(rect)) = (scroll_state, rect_opt) {
                let area = (rect.2 as i64) * (rect.3 as i64);
                if rect.2 >= 180 && rect.3 >= 140 && view_size < 96.0 && pct < 98.5 {
                    if best_scroll.as_ref().is_none_or(|(_, best_a)| area > *best_a) {
                        *best_scroll = Some((ScrollInfo { rect, percent: pct, view_size }, area));
                    }
                }
            }
        }

        if level > 0 && !is_offscreen {
            if let Some(item) =
                describe(&node, kind, rect_opt, scroll_state, level, filter, interactive_only)
            {
                let occluded_by_popup =
                    occluding_popups.iter().any(|&pr| rect_contains(pr, item.rect));
                if !occluded_by_popup
                    && !report.items.iter().any(|ex| near_duplicate_item(ex, &item))
                {
                    report.items.push(item);
                    if report.items.len() >= max_items {
                        report.mark_truncated("itemLimit");
                        return;
                    }
                }
            }
        }

        if level >= max_depth {
            continue;
        }

        let mut repetitive_siblings = 0usize;
        if is_non_list_container(kind) {
            if let Ok(children) = node.find_all_build_cache(TreeScope_Children, control_cond, cache)
            {
                let len = children.length().unwrap_or(0).max(0);
                for idx in 0..len {
                    if started.elapsed() > deadline {
                        report.mark_truncated("deadline");
                        return;
                    }
                    let Ok(element) = children.get_element(idx) else {
                        report.mark_truncated("queryFailed");
                        continue;
                    };
                    let child_kind = element.cached_control_type().unwrap_or(UiaControlTypeId(0));
                    let child_rect = element.cached_bounding_rectangle().ok().and_then(|r| {
                        let (w, h) = (r.right.saturating_sub(r.left), r.bottom.saturating_sub(r.top));
                        (w > 0 && h > 0).then_some((r.left, r.top, w, h))
                    });
                    let child_offscreen = element.cached_is_offscreen().unwrap_or(false);
                    if should_prune_offscreen_node(child_offscreen, child_kind, child_rect, win_rect)
                    {
                        continue;
                    }
                    if should_break_repetitive_siblings(
                        interactive_only,
                        filter.is_some(),
                        child_kind,
                        &mut repetitive_siblings,
                    ) {
                        break;
                    }
                    queue.push_back((element, level + 1));
                }
                continue;
            }
        }

        let mut child = match relative_cached(walker, cache, &node, true) {
            Some(child) => child,
            None => {
                report.mark_truncated("queryFailed");
                continue;
            }
        };
        while let Some(element) = child {
            if started.elapsed() > deadline {
                report.mark_truncated("deadline");
                return;
            }
            let child_kind = element.cached_control_type().unwrap_or(UiaControlTypeId(0));
            let child_rect = element.cached_bounding_rectangle().ok().and_then(|r| {
                let (w, h) = (r.right.saturating_sub(r.left), r.bottom.saturating_sub(r.top));
                (w > 0 && h > 0).then_some((r.left, r.top, w, h))
            });
            let child_offscreen = element.cached_is_offscreen().unwrap_or(false);
            let prune =
                should_prune_offscreen_node(child_offscreen, child_kind, child_rect, win_rect);
            if !prune {
                if should_break_repetitive_siblings(
                    interactive_only,
                    filter.is_some(),
                    child_kind,
                    &mut repetitive_siblings,
                ) {
                    break;
                }
                let next_sibling = relative_cached(walker, cache, &element, false);
                queue.push_back((element, level + 1));
                child = match next_sibling {
                    Some(next) => next,
                    None => {
                        report.mark_truncated("queryFailed");
                        break;
                    }
                };
            } else {
                child = match relative_cached(walker, cache, &element, false) {
                    Some(next) => next,
                    None => {
                        report.mark_truncated("queryFailed");
                        break;
                    }
                };
            }
        }
    }
}

unsafe fn read_scroll(node: &UiaElement) -> Option<(f64, f64)> {
    let scrollable = node
        .get_cached_property_value(UIA_ScrollVerticallyScrollablePropertyId)
        .ok()
        .and_then(|v| var_bool(&v.0))
        .unwrap_or(false);
    if !scrollable {
        return None;
    }
    let pct = node
        .get_cached_property_value(UIA_ScrollVerticalScrollPercentPropertyId)
        .ok()
        .and_then(|v| var_f64(&v.0))
        .filter(|v| v.is_finite() && *v >= 0.0)
        .unwrap_or(0.0);
    let view = node
        .get_cached_property_value(UIA_ScrollVerticalViewSizePropertyId)
        .ok()
        .and_then(|v| var_f64(&v.0))
        .filter(|v| v.is_finite() && *v > 0.0)
        .unwrap_or(100.0);
    Some((pct.clamp(0.0, 100.0), view.clamp(1.0, 100.0)))
}

unsafe fn read_cached_patterns(node: &UiaElement) -> u8 {
    let has = |prop: i32| -> bool {
        node.get_cached_property_value(prop)
            .ok()
            .and_then(|v| var_bool(&v.0))
            .unwrap_or(false)
    };
    let mut mask = 0u8;
    if has(UIA_IsInvokePatternAvailablePropertyId) {
        mask |= PAT_INVOKE;
    }
    if has(UIA_IsValuePatternAvailablePropertyId) {
        mask |= PAT_VALUE;
    }
    if has(UIA_IsTogglePatternAvailablePropertyId) {
        mask |= PAT_TOGGLE;
    }
    if has(UIA_IsSelectionItemPatternAvailablePropertyId) {
        mask |= PAT_SELECT;
    }
    if has(UIA_IsScrollPatternAvailablePropertyId) {
        mask |= PAT_SCROLL;
    }
    if has(UIA_IsExpandCollapsePatternAvailablePropertyId) {
        mask |= PAT_EXPAND;
    }
    mask
}

unsafe fn describe(
    node: &UiaElement,
    kind: UiaControlTypeId,
    rect_opt: Option<(i32, i32, i32, i32)>,
    scroll: Option<(f64, f64)>,
    depth: usize,
    filter: Option<&str>,
    interactive_only: bool,
) -> Option<Item> {
    let rect = rect_opt?;
    if rect.2 < 4 || rect.3 < 4 {
        return None;
    }
    let mut name = node
        .cached_name()
        .map(|v| v.trim().to_string())
        .unwrap_or_default();
    let automation_id = node
        .cached_automation_id()
        .map(|v| v.trim().to_string())
        .unwrap_or_default();
    if name.is_empty() {
        if let Some(help) = node
            .get_cached_property_value(UIA_HelpTextPropertyId)
            .ok()
            .and_then(|v| var_str(&v.0))
        {
            name = help;
        }
    }
    let focusable = node.cached_is_keyboard_focusable().unwrap_or(false);
    let patterns = read_cached_patterns(node);
    let invokable = (patterns & PAT_INVOKE) != 0;
    let interactive = is_interactive_kind(kind) || invokable;
    let icon_sized = rect.2 >= 10 && rect.3 >= 10 && rect.2 <= 120 && rect.3 <= 120;

    if interactive_only {
        if !interactive && scroll.is_none() && !(focusable && !name.is_empty()) {
            return None;
        }
        if name.is_empty()
            && automation_id.is_empty()
            && !matches!(kind, UIA_EditControlTypeId | UIA_ComboBoxControlTypeId)
            && scroll.is_none()
            && !(icon_sized
                && (invokable
                    || matches!(
                        kind,
                        UIA_ButtonControlTypeId
                            | UIA_SplitButtonControlTypeId
                            | UIA_HyperlinkControlTypeId
                            | UIA_CheckBoxControlTypeId
                            | UIA_RadioButtonControlTypeId
                    )))
        {
            return None;
        }
    } else if name.is_empty()
        && automation_id.is_empty()
        && scroll.is_none()
        && !(icon_sized && invokable)
    {
        return None;
    }

    let role = node.cached_localized_control_type().unwrap_or_default();
    if let Some(filter) = filter {
        if ![&name, &automation_id, &role]
            .iter()
            .any(|v| v.to_lowercase().contains(filter))
        {
            return None;
        }
    }

    let enabled = node.cached_is_enabled().unwrap_or(true);
    let disabled = !enabled;
    let is_pwd = node.cached_is_password().unwrap_or(false);
    let read_only = node
        .get_cached_property_value(UIA_ValueIsReadOnlyPropertyId)
        .ok()
        .and_then(|v| var_bool(&v.0))
        .unwrap_or(false);
    let editable = enabled
        && !read_only
        && matches!(
            kind,
            UIA_EditControlTypeId | UIA_ComboBoxControlTypeId | UIA_DocumentControlTypeId
        );

    let value = if matches!(kind, UIA_EditControlTypeId | UIA_ComboBoxControlTypeId) {
        node.get_cached_property_value(UIA_ValueValuePropertyId)
            .ok()
            .and_then(|v| var_str(&v.0))
            .map(|s| if is_pwd { "***".to_string() } else { s })
    } else {
        None
    };

    let toggle = node
        .get_cached_property_value(UIA_ToggleToggleStatePropertyId)
        .ok()
        .and_then(|v| var_i32(&v.0))
        .and_then(|s| match s {
            0 => Some(false),
            1 => Some(true),
            _ => None,
        });
    let selected = node
        .get_cached_property_value(UIA_SelectionItemIsSelectedPropertyId)
        .ok()
        .and_then(|v| var_bool(&v.0))
        .filter(|&b| b);
    let checked = toggle.or(selected);
    let runtime_id = node
        .get_cached_property_value(UIA_RuntimeIdPropertyId)
        .ok()
        .map(|v| var_runtime_id(&v.0))
        .unwrap_or_default();

    Some(Item {
        kind,
        role,
        name: name.chars().take(100).collect(),
        automation_id,
        rect,
        depth,
        disabled,
        editable,
        checked,
        value,
        scroll,
        in_overlay: false,
        runtime_id,
        patterns,
    })
}

unsafe fn relative_cached(
    walker: &UiaTreeWalker,
    cache: &UiaCacheRequest,
    node: &UiaElement,
    first: bool,
) -> Option<Option<UiaElement>> {
    let slot = if first { 10 } else { 12 };
    let call: unsafe extern "system" fn(
        *mut c_void,
        *mut c_void,
        *mut c_void,
        *mut *mut c_void,
    ) -> HRESULT = std::mem::transmute(walker.0.vtbl_slot(slot));
    let mut raw: *mut c_void = null_mut();
    if call(walker.0.as_raw(), node.0.as_raw(), cache.0.as_raw(), &mut raw) < 0 {
        return None;
    }
    Some(ComPtr::from_raw(raw).map(UiaElement))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncation_keeps_the_first_reason() {
        let mut report = Report {
            items: Vec::new(),
            overlay: None,
            scroll: None,
            focused: None,
            truncated: false,
            truncated_by: None,
            visited: 0,
            elapsed_ms: 0,
        };
        report.mark_truncated("itemLimit");
        report.mark_truncated("deadline");
        assert!(report.truncated);
        assert_eq!(report.truncated_by, Some("itemLimit"));
    }

    #[test]
    fn detached_worker_guard_decrements_leaked_counter_on_exit() {
        let leaked = Arc::new(AtomicUsize::new(0));
        let flag = Arc::new(AtomicBool::new(false));
        {
            let _guard = DetachedGuard {
                detached: Arc::clone(&flag),
                leaked: Arc::clone(&leaked),
            };
            if !flag.swap(true, Ordering::AcqRel) {
                leaked.fetch_add(1, Ordering::AcqRel);
            }
            assert_eq!(leaked.load(Ordering::Acquire), 1);
        }
        assert_eq!(
            leaked.load(Ordering::Acquire),
            0,
            "counter must recover when hung worker exits"
        );
    }

    #[test]
    fn semantic_pattern_gating_and_fallback_work_deterministically() {
        assert!(semantic_pattern_supported(PAT_INVOKE, &SemanticOp::Click));
        assert!(semantic_pattern_supported(PAT_TOGGLE, &SemanticOp::Click));
        assert!(semantic_pattern_supported(PAT_TOGGLE, &SemanticOp::Toggle));
        assert!(!semantic_pattern_supported(PAT_INVOKE, &SemanticOp::Toggle));
        assert!(semantic_pattern_supported(
            PAT_VALUE,
            &SemanticOp::SetValue {
                text: "hi".into(),
                clear: true
            }
        ));
        assert!(!semantic_pattern_supported(
            PAT_INVOKE,
            &SemanticOp::SetValue {
                text: "hi".into(),
                clear: true
            }
        ));
        assert!(semantic_pattern_supported(PAT_SELECT, &SemanticOp::Select));
        assert!(semantic_pattern_supported(
            PAT_SCROLL,
            &SemanticOp::Scroll {
                delta: 4,
                horizontal: false
            }
        ));

        let outcome = perform_semantic_action(
            SemanticTarget {
                hwnd: 0,
                runtime_id: vec![],
                name: "Canvas".into(),
                automation_id: String::new(),
                screen_pt: (0, 0),
                patterns: 0,
            },
            SemanticOp::Click,
        );
        assert!(matches!(outcome, SemanticOutcome::Fallback(_)));
    }

    #[test]
    fn versioned_tree_cache_invalidates_on_focus_epoch_window_or_ttl() {
        let t0 = Instant::now();
        let entry = CachedTree {
            win_sig: (0, 0, 1000, 700, 42),
            focus_ver: 5,
            manual_epoch: 10,
            cached_at: t0,
            report: Report {
                items: Vec::new(),
                overlay: None,
                scroll: None,
                focused: None,
                truncated: false,
                truncated_by: None,
                visited: 5,
                elapsed_ms: 12,
            },
        };
        assert!(cache_entry_valid(
            &entry,
            (0, 0, 1000, 700, 42),
            5,
            10,
            t0 + Duration::from_millis(200)
        ));
        assert!(!cache_entry_valid(
            &entry,
            (10, 0, 1000, 700, 42),
            5,
            10,
            t0 + Duration::from_millis(50)
        ));
        assert!(!cache_entry_valid(
            &entry,
            (0, 0, 1000, 700, 99),
            5,
            10,
            t0 + Duration::from_millis(50)
        ));
        assert!(!cache_entry_valid(
            &entry,
            (0, 0, 1000, 700, 42),
            6,
            10,
            t0 + Duration::from_millis(50)
        ));
        assert!(!cache_entry_valid(
            &entry,
            (0, 0, 1000, 700, 42),
            5,
            11,
            t0 + Duration::from_millis(50)
        ));
        assert!(!cache_entry_valid(
            &entry,
            (0, 0, 1000, 700, 42),
            5,
            10,
            t0 + TREE_CACHE_TTL
        ));
    }

    #[test]
    fn repetitive_siblings_break_at_cap_and_non_list_containers_exclude_lists() {
        assert!(is_non_list_container(UIA_WindowControlTypeId));
        assert!(is_non_list_container(UIA_PaneControlTypeId));
        assert!(is_non_list_container(UIA_ToolBarControlTypeId));
        assert!(is_non_list_container(UIA_MenuControlTypeId));
        assert!(is_non_list_container(UIA_CustomControlTypeId));
        assert!(!is_non_list_container(UIA_ListControlTypeId));
        assert!(!is_non_list_container(UIA_TableControlTypeId));
        assert!(!is_non_list_container(UIA_TreeControlTypeId));
        assert!(!is_non_list_container(UIA_DataGridControlTypeId));

        let mut count = 0;
        for _ in 0..FAST_REPETITIVE_SIBLING_CAP {
            assert!(!should_break_repetitive_siblings(
                true,
                false,
                UIA_ListItemControlTypeId,
                &mut count
            ));
        }
        assert!(should_break_repetitive_siblings(
            true,
            false,
            UIA_ListItemControlTypeId,
            &mut count
        ));
        let mut filtered = 0;
        for _ in 0..50 {
            assert!(!should_break_repetitive_siblings(
                true,
                true,
                UIA_ListItemControlTypeId,
                &mut filtered
            ));
        }
    }

    #[test]
    fn offscreen_containers_inside_window_are_not_pruned_while_leaves_are() {
        let win = (0, 0, 1200, 800);
        assert!(should_prune_offscreen_node(
            true,
            UIA_ButtonControlTypeId,
            Some((100, 100, 80, 30)),
            win
        ));
        assert!(!should_prune_offscreen_node(
            true,
            UIA_PaneControlTypeId,
            Some((0, 0, 1200, 800)),
            win
        ));
        assert!(!should_prune_offscreen_node(
            true,
            UIA_GroupControlTypeId,
            None,
            win
        ));
        assert!(should_prune_offscreen_node(
            true,
            UIA_PaneControlTypeId,
            Some((2500, 0, 400, 400)),
            win
        ));
    }

    #[test]
    fn outside_point_avoids_overlay_and_existing_controls() {
        let win = (0, 0, 1200, 800);
        let ov = (400, 200, 300, 220);
        let pt = compute_outside_point(win, ov, &[]).expect("safe outside point");
        assert!(pt.0 < ov.0 || pt.0 > ov.0 + ov.2 || pt.1 < ov.1 || pt.1 > ov.1 + ov.3);
        assert!(pt.0 >= win.0 && pt.0 <= win.0 + win.2 && pt.1 >= win.1 && pt.1 <= win.1 + win.3);
    }

    #[test]
    fn focus_handler_com_lifecycle_and_event_bump() {
        let before = FOCUS_EVENT_VERSION.load(Ordering::Acquire);
        let ptr = create_focus_handler();
        unsafe {
            let qi: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT =
                std::mem::transmute(ptr.vtbl_slot(0));
            let mut out = null_mut();
            assert_eq!(qi(ptr.as_raw(), &IID_IUIAutomationFocusChangedEventHandler, &mut out), S_OK);
            assert_eq!(out, ptr.as_raw());
            // Release the extra ref acquired by QI.
            let _extra = ComPtr::from_raw(out).unwrap();
            let on_evt: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HRESULT =
                std::mem::transmute(ptr.vtbl_slot(3));
            assert_eq!(on_evt(ptr.as_raw(), null_mut()), S_OK);
        }
        assert!(FOCUS_EVENT_VERSION.load(Ordering::Acquire) > before);
        drop(ptr);
    }

    #[test]
    #[ignore = "needs a real desktop: cargo test --lib uia_reads_a_real_window -- --ignored"]
    fn uia_reads_a_real_window() {
        let own = std::process::id();
        let target = crate::win32_capture::Window::all().ok().and_then(|all| {
            all.into_iter().find(|w| {
                w.pid().ok() != Some(own)
                    && w.is_minimized().ok() == Some(false)
                    && w.width().ok().unwrap_or(0) > 200
                    && w.height().ok().unwrap_or(0) > 200
            })
        });
        let Some(window) = target else { return };
        let report = collect_fast(window.id().unwrap(), 60, None).expect("fast UIA query");
        assert!(report.visited > 1, "only the root was reachable");
        assert!(report.elapsed_ms < 1000, "query took {} ms", report.elapsed_ms);
    }
}
