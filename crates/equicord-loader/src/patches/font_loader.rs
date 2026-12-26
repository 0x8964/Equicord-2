use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::ffi::c_void;
use std::io::Read;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex};

use iced_x86::{Code, Decoder, DecoderOptions, Instruction, Mnemonic, OpKind, Register};

use super::locate::functions_referencing;
use crate::api::{settings_model, styles};
use crate::components::gpui;
use crate::utils::arguments::Abi;
use crate::utils::hook::Hook;
use crate::utils::image::Image;
use crate::utils::intern::{Interner, PoolFull};

const MOST_FONT_FAMILIES: usize = 32;
const MOST_FONT_FAMILY_BYTES: usize = 23;
const MAX_FONT_FAMILY_BYTES: usize = 128;
const MOST_FONT_FILES: usize = 6;
const MAX_FONT_FILE_BYTES: usize = 8 << 20;
const MAX_PENDING_FONT_BYTES: usize = 16 << 20;
const MAX_FONT_CSS_BYTES: usize = 512 << 10;
const NATIVE_FONT_ENTRY_SIZE: usize = 0x18;
const NATIVE_FONT_ENTRY_ALIGN: usize = 8;
const SENTINEL_MISSING_FONT: &str = "__eq_missing__";

static RESOLVE_FONT_TRAMP: AtomicUsize = AtomicUsize::new(0);
#[cfg(all(windows, target_arch = "x86_64"))]
static FONT_ID_TRAMP: AtomicUsize = AtomicUsize::new(0);
static INSTALLED: AtomicBool = AtomicBool::new(false);
static INSTALLING: AtomicBool = AtomicBool::new(false);
static FONT_LOADER_FAMILY: AtomicPtr<&'static str> = AtomicPtr::new(std::ptr::null_mut());
static FONT_LOADER_CODE_FAMILY: AtomicPtr<&'static str> = AtomicPtr::new(std::ptr::null_mut());
static FAMILY_NAMES: Interner = Interner::new(
    "font families",
    MOST_FONT_FAMILIES,
    MOST_FONT_FAMILIES * MAX_FONT_FAMILY_BYTES,
);
static CSS_FAMILY_NAMES: Interner = Interner::new("css font families", 64, 64 * MAX_FONT_FAMILY_BYTES);
static FONT_FAMILIES: Mutex<Vec<&'static &'static str>> = Mutex::new(Vec::new());
static FONT_REGISTERED: Mutex<Option<HashSet<String>>> = Mutex::new(None);
static FONT_FAILED: Mutex<Option<HashSet<String>>> = Mutex::new(None);
#[derive(PartialEq)]
enum FaceName {
    Local(String),
    Remote(String),
}

#[derive(Default)]
struct FaceNames {
    active: HashMap<String, FaceName>,
    registered: HashMap<String, String>,
}

static FONT_ALIASES: LazyLock<Mutex<FaceNames>> = LazyLock::new(Mutex::default);
static ALIAS_REVISION: AtomicUsize = AtomicUsize::new(0);
type FontStack = Arc<[&'static str]>;
static UI_STACK: LazyLock<Mutex<FontStack>> = LazyLock::new(Mutex::default);
static CODE_STACK: LazyLock<Mutex<FontStack>> = LazyLock::new(Mutex::default);
static FONT_ADD_FONTS: AtomicUsize = AtomicUsize::new(0);
static FONT_ALLOC: AtomicUsize = AtomicUsize::new(0);
static FONT_PENDING: Mutex<Vec<Vec<u8>>> = Mutex::new(Vec::new());
static FONT_PENDING_READY: AtomicBool = AtomicBool::new(false);
static FONT_CACHE_DIRTY: AtomicBool = AtomicBool::new(false);
static TEXT_SYSTEM: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
static THEME_FONT_ACTIVE: AtomicBool = AtomicBool::new(false);
static SETTINGS_LISTENER: AtomicBool = AtomicBool::new(false);
static CAPTURE_ARGUMENT: AtomicUsize = AtomicUsize::new(usize::MAX);
static CAPTURE_FIELD: AtomicUsize = AtomicUsize::new(usize::MAX);
static CAPTURE_ADJUST: AtomicUsize = AtomicUsize::new(usize::MAX);
static CAPTURE_TRAMP: AtomicUsize = AtomicUsize::new(0);

const BUILTIN_FONT_FAMILIES: [&str; 19] = [
    "gg sans",
    "gg mono",
    "gg sans mono",
    "ggsans",
    ".SystemUIFont",
    ".SystemFont",
    "serif",
    "sans-serif",
    "monospace",
    "system-ui",
    "ui-serif",
    "ui-sans-serif",
    "ui-monospace",
    "ui-rounded",
    "emoji",
    "math",
    "fangsong",
    "cursive",
    "fantasy",
];

const UI_FONT_FAMILIES: [&str; 25] = [
    "gg sans",
    ".SystemUIFont",
    ".SystemFont",
    "system-ui",
    "ui-sans-serif",
    "sans-serif",
    "ABC Ginto Nord",
    "ABC Ginto Discord Nord",
    "ABC Ginto Normal",
    "ABC Ginto",
    "ABC Ginto Discord",
    "ABC Ginto Discord Normal",
    "Segoe UI Variable",
    "Segoe UI",
    "Noto Sans",
    "Roboto",
    "Helvetica",
    "Helvetica Neue",
    "Arial",
    "Inter",
    "San Francisco",
    ".SF NS Text",
    ".SF NS Display",
    "Cantarell",
    "Ubuntu",
];

const CODE_FONT_FAMILIES: [&str; 17] = [
    "gg sans mono",
    "gg mono",
    "monospace",
    "ui-monospace",
    "Lilex",
    "Consolas",
    "Courier New",
    "Cascadia Mono",
    "Cascadia Code",
    "SF Mono",
    "Menlo",
    "Monaco",
    "JetBrains Mono",
    "Fira Code",
    "Source Code Pro",
    "Roboto Mono",
    "Ubuntu Mono",
];

/// Classic Safari. Google Fonts CSS2 serves `.ttf` to this agent and `woff2` to current browsers.
const CLASSIC_FONT_USER_AGENT: &str = "Mozilla/5.0 (Macintosh; U; Intel Mac OS X 10_6_8; en-us) AppleWebKit/533.21.1";

// Owned Cow<[u8]> and Vec both use capacity, pointer, length in the checked
// registration wrapper. Only Phoenix may free buffers from its allocator.
#[repr(C)]
struct NativeBuffer<T> {
    capacity: usize,
    data: *mut T,
    length: usize,
}

type NativeFontList = NativeBuffer<NativeBuffer<u8>>;

#[cfg_attr(target_arch = "aarch64", allow(dead_code))]
fn hookable(image: &Image, target: usize) -> Result<(), String> {
    if image.arm64 {
        return Ok(());
    }
    let abi = crate::utils::arguments::abi(image).map_err(|e| e.describe("FontLoader"))?;
    crate::utils::arguments::forwards(image, target, resolve_font_arguments(abi)?.len())
        .map_err(|refusal| refusal.describe("FontLoader: hook target"))
}

fn resolve_font_arguments(abi: Abi) -> Result<&'static [Register], String> {
    match abi {
        Abi::Win64 => Ok(&[Register::RCX, Register::RDX, Register::R8]),
        Abi::SysV => Ok(&[Register::RDI, Register::RSI]),
        Abi::Arm64 => Err("ARM64 argument forwarding validation is not available".to_owned()),
    }
}

fn writes_register(ins: &Instruction, register: Register, abi: Abi) -> bool {
    (ins.op0_kind() == OpKind::Register && ins.op0_register() == register)
        || (ins.mnemonic() == Mnemonic::Call
            && match abi {
                Abi::Win64 => matches!(
                    register,
                    Register::RAX
                        | Register::RCX
                        | Register::RDX
                        | Register::R8
                        | Register::R9
                        | Register::R10
                        | Register::R11
                ),
                Abi::SysV => matches!(
                    register,
                    Register::RAX
                        | Register::RCX
                        | Register::RDX
                        | Register::RSI
                        | Register::RDI
                        | Register::R8
                        | Register::R9
                        | Register::R10
                        | Register::R11
                ),
                Abi::Arm64 => false,
            })
}

fn register_forwards_argument(
    instructions: &[Instruction],
    before: usize,
    register: Register,
    argument: Register,
    abi: Abi,
    depth: usize,
) -> bool {
    if depth > 16 {
        return false;
    }
    let Some((at, ins)) = instructions[..before]
        .iter()
        .enumerate()
        .rev()
        .find(|(_, ins)| writes_register(ins, register, abi))
    else {
        return register == argument;
    };
    if ins.mnemonic() != Mnemonic::Mov || ins.op0_register() != register {
        return false;
    }
    if ins.op1_kind() == OpKind::Register {
        return register_forwards_argument(instructions, at, ins.op1_register(), argument, abi, depth + 1);
    }
    if ins.op1_kind() != OpKind::Memory || ins.memory_base() != Register::RBP || ins.memory_index() != Register::None {
        return false;
    }
    let displacement = ins.memory_displacement64();
    let Some((store_at, store)) = instructions[..at].iter().enumerate().rev().find(|(_, prior)| {
        prior.mnemonic() == Mnemonic::Mov
            && prior.op0_kind() == OpKind::Memory
            && prior.memory_base() == Register::RBP
            && prior.memory_index() == Register::None
            && prior.memory_displacement64() == displacement
    }) else {
        return false;
    };
    store.op1_kind() == OpKind::Register
        && register_forwards_argument(instructions, store_at, store.op1_register(), argument, abi, depth + 1)
}

fn validate_resolve_font_candidate(image: &Image, candidate: usize, slow_fn: usize) -> Result<(), String> {
    let abi = crate::utils::arguments::abi(image).map_err(|refusal| refusal.describe("FontLoader"))?;
    let arguments = resolve_font_arguments(abi)?;
    let (start, end) = image.function_bounds(candidate).ok_or("candidate has no bounds")?;
    let size = end - start;
    let code = image.read(start, size).ok_or("candidate code unreadable")?;
    let instructions: Vec<Instruction> = Decoder::with_ip(64, code, start as u64, DecoderOptions::NONE)
        .into_iter()
        .collect();

    let forwards_text_system_and_font = instructions.iter().enumerate().any(|(at, ins)| {
        ins.mnemonic() == Mnemonic::Call
            && ins.op0_kind() == OpKind::NearBranch64
            && ins.near_branch_target() as usize == slow_fn
            && arguments
                .iter()
                .all(|&reg| register_forwards_argument(&instructions, at, reg, reg, abi, 0))
    });
    if !forwards_text_system_and_font {
        return Err(format!("does not forward {arguments:?} to gpui::text_system"));
    }
    if abi == Abi::Win64 && !writes_font_result(&instructions, slow_fn) {
        return Err("missing two-word result through the first argument".to_owned());
    }
    let (start, end) = image.function_bounds(slow_fn).ok_or("missing fallback loop")?;
    let code = image.read(start, end - start).ok_or("unreadable fallback loop")?;
    let fallback: Vec<_> = Decoder::with_ip(64, code, start as u64, DecoderOptions::NONE)
        .into_iter()
        .collect();
    if !fallback.windows(5).any(|window| {
        let step = &window[4];
        step.code() == Code::Add_rm64_imm8
            && step.op0_kind() == OpKind::Register
            && usize::from(step.immediate8()) == size_of::<NativeFont>()
            && window[..4].iter().any(|ins| ins.mnemonic() == Mnemonic::Call)
            && window[..4].iter().any(|ins| {
                ins.mnemonic() == Mnemonic::Mov
                    && ins.op0_register() == Register::R8
                    && ins.op1_register() == step.op0_register()
            })
    }) && abi == Abi::Win64
    {
        return Err("fallback font stride or argument changed".to_owned());
    }

    Ok(())
}

fn writes_font_result(code: &[Instruction], slow_fn: usize) -> bool {
    // The cache hit block can follow the epilogue in address order. Trace the saved
    // result pointer at the slow call, before the epilogue restores that register.
    let Some((at, ret)) = code.windows(2).enumerate().find_map(|(at, pair)| {
        let [call, ret] = pair else { return None };
        (call.mnemonic() == Mnemonic::Call
            && call.op0_kind() == OpKind::NearBranch64
            && call.near_branch_target() as usize == slow_fn
            && ret.mnemonic() == Mnemonic::Mov
            && ret.op0_register() == Register::RAX
            && ret.op1_kind() == OpKind::Register)
            .then_some((at, ret.op1_register()))
    }) else {
        return false;
    };
    if !register_forwards_argument(code, at, ret, Register::RCX, Abi::Win64, 0) {
        return false;
    }
    code.windows(2).any(|pair| {
        let [id, tag] = pair else { return false };
        id.code() == Code::Mov_rm64_r64
            && id.op0_kind() == OpKind::Memory
            && id.memory_displacement64() == 8
            && id.memory_index() == Register::None
            && tag.code() == Code::Mov_rm64_imm32
            && tag.op0_kind() == OpKind::Memory
            && tag.immediate32() == 1
            && tag.memory_displacement64() == 0
            && tag.memory_index() == Register::None
            && tag.memory_base() == id.memory_base()
            && id.memory_base() == ret
    })
}

fn font_fallback(image: &Image) -> Result<usize, String> {
    if image.arm64 {
        return Err("ARM64 argument forwarding validation is not available".to_owned());
    }
    let ts_fns = functions_referencing(image, b"gpui::text_system");

    if ts_fns.is_empty() {
        return Err("gpui::text_system not found".to_owned());
    }

    ts_fns
        .iter()
        .filter_map(|&f| image.function_bounds(f).map(|(s, e)| (e - s, f)))
        .min_by_key(|&(size, _)| size)
        .map(|(_, f)| f)
        .ok_or_else(|| "gpui::text_system missing bounds".to_owned())
}

fn locate_font_loader(image: &Image, slow: usize) -> Result<usize, String> {
    let mut callers: Vec<usize> = image
        .call_refs(slow)
        .into_iter()
        .filter_map(|site| image.function_start(site))
        .collect();

    callers.sort_unstable();
    callers.dedup();

    let mut valid = Vec::new();
    let mut validation_errors = Vec::new();

    for candidate in callers {
        if image.function_bounds(candidate).is_none() {
            continue;
        }

        if hookable(image, candidate).is_err() {
            validation_errors.push(format!("{:#x}: not hookable", candidate - image.base));
            continue;
        }

        match validate_resolve_font_candidate(image, candidate, slow) {
            Ok(()) => valid.push(candidate),
            Err(e) => validation_errors.push(format!("{:#x}: {}", candidate - image.base, e)),
        }
    }

    if valid.len() == 1 {
        Ok(valid[0])
    } else {
        let mut msg = format!("TextSystem::resolve_font unresolved ({} valid candidates)", valid.len());
        if !validation_errors.is_empty() {
            msg.push_str("; rejected: ");
            msg.push_str(&validation_errors.join(", "));
        }
        Err(msg)
    }
}

// The other Win64 caller unwraps the same result locally and returns only FontId.
#[cfg(any(test, all(windows, target_arch = "x86_64")))]
fn locate_font_id(image: &Image, slow: usize) -> Result<usize, String> {
    if crate::utils::arguments::abi(image) != Ok(Abi::Win64) {
        return Err("scalar FontId ABI only verified on Win64".into());
    }
    let mut found = BTreeSet::new();
    for site in image.call_refs(slow) {
        let Some((start, end)) = image.function_bounds(site) else {
            continue;
        };
        let code = super::locate::x86_code(image, start, end);
        let Some(at) = code.iter().position(|ins| ins.ip() as usize == site) else {
            continue;
        };
        if scalar_font_call(&code, at, slow) {
            found.insert(start);
        }
    }
    let Some(entry) = found.pop_first().filter(|_| found.is_empty()) else {
        return Err("no unique scalar FontId caller".into());
    };
    super::locate::x86_entry(image, entry, 2)
}

#[cfg(any(test, all(windows, target_arch = "x86_64")))]
fn scalar_font_call(code: &[Instruction], at: usize, slow: usize) -> bool {
    let Some([call, tag, failed, id]) = code.get(at..at + 4) else {
        return false;
    };
    let Some(out) = code[..at]
        .iter()
        .rev()
        .find(|ins| writes_register(ins, Register::RCX, Abi::Win64))
    else {
        return false;
    };
    let local = |ins: &Instruction| ins.memory_base() == Register::RBP && ins.memory_index() == Register::None;
    call.mnemonic() == Mnemonic::Call
        && call.op0_kind() == OpKind::NearBranch64
        && call.near_branch_target() as usize == slow
        && register_forwards_argument(code, at, Register::RDX, Register::RCX, Abi::Win64, 0)
        && register_forwards_argument(code, at, Register::R8, Register::RDX, Abi::Win64, 0)
        && out.code() == Code::Lea_r64_m
        && local(out)
        && tag.code() == Code::Cmp_rm8_imm8
        && local(tag)
        && tag.memory_displacement64() == out.memory_displacement64()
        && tag.immediate8() == 0
        && failed.mnemonic() == Mnemonic::Je
        && id.code() == Code::Mov_r64_rm64
        && id.op0_register() == Register::RAX
        && local(id)
        && id.memory_displacement64() == out.memory_displacement64().wrapping_add(8)
        && code[at + 4..]
            .iter()
            .take_while(|ins| ins.mnemonic() != Mnemonic::Ret)
            .all(|ins| !writes_register(ins, Register::RAX, Abi::Win64))
        && code[at + 4..].iter().any(|ins| ins.mnemonic() == Mnemonic::Ret)
}

#[derive(Debug, Clone, Copy)]
#[cfg_attr(target_arch = "aarch64", allow(dead_code))]
pub struct FontRegistration {
    pub add_fonts: usize,
    pub alloc: usize,
    pub wrapper: usize,
}

#[cfg_attr(target_arch = "aarch64", allow(dead_code))]
pub fn locate_font_registration(image: &Image) -> Result<FontRegistration, String> {
    let sites: Vec<usize> = image
        .find(b"mana-gpui: failed to register a font")
        .into_iter()
        .flat_map(|at| image.lea_refs(at))
        .collect();
    let functions: Vec<usize> = sites
        .iter()
        .filter_map(|&site| image.function_start(site))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let (&[register], Some(&message)) = (&functions[..], sites.iter().min()) else {
        return Err(format!("font registration not unique ({} matches)", functions.len()));
    };
    let code = image
        .read(register, message - register)
        .ok_or("font registration outside image")?;
    let code: Vec<Instruction> = Decoder::with_ip(64, code, register as u64, DecoderOptions::NONE)
        .into_iter()
        .collect();
    let checked: Vec<(usize, usize)> = code
        .windows(4)
        .enumerate()
        .filter_map(|(at, next)| {
            let target = gpui::call_target(image, &next[0])?;
            let tests = |ins: &Instruction, register: Register| {
                ins.mnemonic() == Mnemonic::Test && ins.op0_register() == register && ins.op1_register() == register
            };
            let after: Vec<&Instruction> = next[1..].iter().filter(|ins| ins.mnemonic() != Mnemonic::Nop).collect();
            let first = *after.first()?;
            let kept = (first.mnemonic() == Mnemonic::Mov && first.op1_register() == Register::RAX)
                .then(|| first.op0_register());
            let tested = tests(first, Register::RAX)
                || kept.is_some_and(|kept| {
                    after
                        .get(1)
                        .is_some_and(|ins| tests(ins, kept) || tests(ins, Register::RAX))
                });
            tested.then_some((at, target))
        })
        .collect();
    let [.., (alloc_at, alloc), (_, add_fonts)] = checked[..] else {
        return Err("TextSystem::add_fonts call not found".to_owned());
    };
    let args = match crate::utils::arguments::abi(image) {
        Ok(crate::utils::arguments::Abi::Win64) => [Register::ECX, Register::EDX],
        Ok(crate::utils::arguments::Abi::SysV) => [Register::EDI, Register::ESI],
        Ok(crate::utils::arguments::Abi::Arm64) => return Err("ARM64 font registration is not available".to_owned()),
        Err(refusal) => return Err(refusal.describe("FontLoader")),
    };
    if std::mem::size_of::<Cow<'static, [u8]>>() != NATIVE_FONT_ENTRY_SIZE
        || std::mem::align_of::<Cow<'static, [u8]>>() != NATIVE_FONT_ENTRY_ALIGN
    {
        return Err("Rust Cow font entry layout does not match Phoenix".to_owned());
    }
    let sets = |value: u64, register: Register| {
        code[alloc_at.saturating_sub(2)..alloc_at].iter().any(|ins| {
            ins.code() == Code::Mov_r32_imm32 && ins.op0_register() == register && u64::from(ins.immediate32()) == value
        })
    };
    if !sets(NATIVE_FONT_ENTRY_SIZE as u64, args[0]) || !sets(NATIVE_FONT_ENTRY_ALIGN as u64, args[1]) {
        return Err(format!("font list allocation at {:#x} changed", code[alloc_at].ip()));
    }
    Ok(FontRegistration {
        add_fonts,
        alloc,
        wrapper: register,
    })
}

#[cfg(target_os = "macos")]
mod coretext_fonts {
    use std::ffi::c_void;
    use std::path::Path;

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFURLCreateFromFileSystemRepresentation(
            allocator: *const c_void,
            buffer: *const u8,
            buf_len: isize,
            is_directory: u8,
        ) -> *const c_void;
        fn CFRelease(cf: *const c_void);
    }

    #[link(name = "CoreText", kind = "framework")]
    unsafe extern "C" {
        fn CTFontManagerRegisterFontsForURL(font_url: *const c_void, scope: u32, error: *mut *const c_void) -> u8;
    }

    pub fn register_font_file(path: &Path) -> bool {
        let Some(s) = path.to_str() else {
            return false;
        };
        let bytes = s.as_bytes();
        // SAFETY: `bytes` is a valid UTF-8 filesystem path; scope 1 = kCTFontManagerScopeProcess.
        unsafe {
            let url =
                CFURLCreateFromFileSystemRepresentation(std::ptr::null(), bytes.as_ptr(), bytes.len() as isize, 0);
            if url.is_null() {
                return false;
            }
            let ok = CTFontManagerRegisterFontsForURL(url, 1, std::ptr::null_mut()) != 0;
            CFRelease(url);
            ok
        }
    }
}

/// Why a font family is not handed to Phoenix.
#[derive(Debug, PartialEq)]
enum FamilyRefused {
    TooLong,
    Full(PoolFull),
}

fn publish_font_family(slot: &AtomicPtr<&'static str>, family: &str) -> Result<(), FamilyRefused> {
    publish_in(slot, family, &FAMILY_NAMES, &FONT_FAMILIES)
}

fn publish_in(
    slot: &AtomicPtr<&'static str>,
    family: &str,
    names: &Interner,
    cells: &Mutex<Vec<&'static &'static str>>,
) -> Result<(), FamilyRefused> {
    if family.len() > MAX_FONT_FAMILY_BYTES {
        crate::log(&format!(
            "font_loader: the family name is {} bytes, longer than the {MAX_FONT_FAMILY_BYTES} kept, pick a shorter one",
            family.len()
        ));
        return Err(FamilyRefused::TooLong);
    }
    let name = names.get(family).map_err(FamilyRefused::Full)?;
    let mut families = cells.lock().unwrap_or_else(|e| e.into_inner());
    let cell = match families.iter().find(|&&&known| std::ptr::eq(known, name)) {
        Some(&cell) => cell,
        None => {
            let cell: &'static &'static str = Box::leak(Box::new(name));
            families.push(cell);
            cell
        }
    };
    slot.store((cell as *const &'static str).cast_mut(), Ordering::Release);
    Ok(())
}

fn publish_stack(target: &Mutex<FontStack>, stack: &[String]) -> bool {
    let mut interned = Vec::new();
    for family in stack.iter().take(MOST_FONT_FAMILIES) {
        if family.len() > MAX_FONT_FAMILY_BYTES {
            continue;
        }
        if let Ok(name) = FAMILY_NAMES.get(family) {
            interned.push(name);
        }
    }
    let mut previous = target.lock().unwrap_or_else(|e| e.into_inner());
    if previous.as_ref() == interned {
        return false;
    }
    *previous = interned.into();
    true
}

fn mark_font_failed(family: &str, failed: bool) {
    let mut guard = FONT_FAILED.lock().unwrap_or_else(|e| e.into_inner());
    let set = guard.get_or_insert_with(HashSet::new);
    let changed = if failed {
        set.len() < MOST_FONT_FAMILIES && set.insert(family.to_ascii_lowercase())
    } else {
        set.remove(&family.to_ascii_lowercase())
    };
    drop(guard);
    if changed {
        request_font_refresh();
    }
}

fn request_font_refresh() {
    if !FONT_CACHE_DIRTY.swap(true, Ordering::AcqRel) && SETTINGS_LISTENER.load(Ordering::Acquire) {
        gpui::redraw_workspace();
    }
}

fn is_font_failed(family: &str) -> bool {
    FONT_FAILED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .is_some_and(|set| !set.is_empty() && set.contains(&family.to_ascii_lowercase()))
}

pub(crate) fn select_from_stack(stack: &[String]) -> Option<&str> {
    stack.iter().find(|family| !is_font_failed(family)).map(String::as_str)
}

fn is_font_data(bytes: &[u8]) -> bool {
    matches!(bytes.get(..4), Some(b"\0\x01\0\0" | b"OTTO" | b"true" | b"typ1"))
}

fn read_font_file(path: &std::path::Path) -> std::io::Result<Option<Vec<u8>>> {
    let mut bytes = Vec::new();
    std::fs::File::open(path)?
        .take((MAX_FONT_FILE_BYTES + 1) as u64)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MAX_FONT_FILE_BYTES || !is_font_data(&bytes) {
        return Ok(None);
    }
    Ok(Some(bytes))
}

fn google_font_url(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else {
        return false;
    };
    let Some((host, path)) = rest.split_once('/') else {
        return false;
    };
    matches!(host, "fonts.googleapis.com" | "fonts.gstatic.com")
        && !path.is_empty()
        && path.bytes().all(|byte| {
            matches!(
                byte,
                b'A'..=b'Z'
                    | b'a'..=b'z'
                    | b'0'..=b'9'
                    | b'-'
                    | b'_'
                    | b'.'
                    | b'/'
                    | b'%'
                    | b'+'
                    | b'?'
                    | b'='
                    | b'&'
                    | b':'
                    | b'@'
                    | b';'
                    | b','
            )
        })
}

fn google_face_urls(css: &str) -> Vec<&str> {
    let mut seen = HashSet::new();
    css.split("url(")
        .skip(1)
        .filter_map(|part| {
            let end = part.find(')')?;
            let url = part[..end].trim().trim_matches(|c| c == '\'' || c == '"');
            (google_font_url(url)
                && url.starts_with("https://fonts.gstatic.com/")
                && (url.ends_with(".ttf") || url.ends_with(".otf"))
                && seen.insert(url))
            .then_some(url)
        })
        .collect()
}

fn google_faces(encoded: &str, fetch: impl Fn(&str) -> Option<Vec<u8>>) -> Vec<String> {
    for axes in [":wght@400;500;600;700", ""] {
        let url = format!("https://fonts.googleapis.com/css2?family={encoded}{axes}&display=swap");
        let Some(css) = fetch(&url).filter(|bytes| bytes.len() <= MAX_FONT_CSS_BYTES) else {
            continue;
        };
        let css = String::from_utf8_lossy(&css);
        let faces = google_face_urls(&css);
        if !faces.is_empty() {
            return faces.into_iter().take(MOST_FONT_FILES).map(str::to_owned).collect();
        }
    }
    Vec::new()
}

fn font_stylesheet(url: &str) -> Option<Vec<u8>> {
    fetch_google_bytes(url, MAX_FONT_CSS_BYTES).or_else(|| crate::api::rest::download_https(url))
}

fn download_font_face(url: &str) -> Option<Vec<u8>> {
    fetch_google_bytes(url, MAX_FONT_FILE_BYTES)
        .or_else(|| crate::api::rest::download_https(url))
        .filter(|bytes| bytes.len() <= MAX_FONT_FILE_BYTES && is_font_data(bytes))
}

fn fetch_google_bytes(url: &str, max_bytes: usize) -> Option<Vec<u8>> {
    if max_bytes == 0 || !google_font_url(url) {
        return None;
    }
    let limit = max_bytes.to_string();
    let mut command = google_font_command();
    command.args([
        "-fsSL",
        "--proto",
        "=https",
        "--max-time",
        "12",
        "--max-filesize",
        &limit,
        "-A",
        CLASSIC_FONT_USER_AGENT,
        "--",
        url,
    ]);
    let output = command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    (output.status.success() && !output.stdout.is_empty() && output.stdout.len() <= max_bytes).then_some(output.stdout)
}

#[cfg(windows)]
fn google_font_command() -> std::process::Command {
    use std::os::windows::process::CommandExt;
    let curl = std::env::var_os("SystemRoot")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from("C:\\Windows"))
        .join("System32")
        .join("curl.exe");
    let mut command = std::process::Command::new(curl);
    command.creation_flags(0x08000000);
    command
}

#[cfg(target_os = "macos")]
fn google_font_command() -> std::process::Command {
    std::process::Command::new("/usr/bin/curl")
}

#[cfg(all(not(windows), not(target_os = "macos")))]
fn google_font_command() -> std::process::Command {
    let mut command = std::process::Command::new("curl");
    command.env_remove("LD_PRELOAD").env_remove("DYLD_INSERT_LIBRARIES");
    command
}

fn queue_font_files(ttf_files: Vec<std::path::PathBuf>) -> bool {
    #[cfg(target_os = "macos")]
    {
        let mut registered = false;
        for file in ttf_files {
            match read_font_file(&file) {
                Ok(Some(_)) if coretext_fonts::register_font_file(&file) => registered = true,
                Ok(Some(_)) | Ok(None) => crate::log(&format!(
                    "FontLoader: CoreText rejected invalid or oversized {}",
                    file.display()
                )),
                Err(error) => crate::log(&format!("FontLoader: cannot read {}: {error}", file.display())),
            }
        }
        if registered {
            gpui::redraw_workspace();
        }
        registered
    }
    #[cfg(not(target_os = "macos"))]
    {
        let mut total = 0usize;
        let fonts: Vec<Vec<u8>> = ttf_files
            .iter()
            .filter_map(|file| match read_font_file(file) {
                Ok(Some(bytes)) if total + bytes.len() <= MAX_PENDING_FONT_BYTES => {
                    total += bytes.len();
                    Some(bytes)
                }
                Ok(Some(_)) => {
                    crate::log(&format!(
                        "FontLoader: pending fonts exceed {MAX_PENDING_FONT_BYTES} bytes"
                    ));
                    None
                }
                Ok(None) => None,
                Err(error) => {
                    crate::log(&format!("FontLoader: cannot read {}: {error}", file.display()));
                    None
                }
            })
            .collect();
        let mut queued = false;
        if !fonts.is_empty() {
            let mut pending = FONT_PENDING.lock().unwrap_or_else(|e| e.into_inner());
            let mut pending_bytes: usize = pending.iter().map(Vec::len).sum();
            for bytes in fonts {
                if pending_bytes + bytes.len() > MAX_PENDING_FONT_BYTES {
                    crate::log(&format!(
                        "FontLoader: pending fonts exceed {MAX_PENDING_FONT_BYTES} bytes"
                    ));
                    break;
                }
                pending_bytes += bytes.len();
                pending.push(bytes);
                queued = true;
            }
            if queued {
                FONT_PENDING_READY.store(true, Ordering::Release);
            }
        }
        if queued {
            gpui::redraw_workspace();
        }
        queued
    }
}

fn reserve_family(family: &str) -> bool {
    if family.is_empty() || family.len() > MAX_FONT_FAMILY_BYTES {
        return false;
    }
    let mut guard = FONT_REGISTERED.lock().unwrap_or_else(|e| e.into_inner());
    let set = guard.get_or_insert_with(HashSet::new);
    set.len() < MOST_FONT_FAMILIES && set.insert(family.to_ascii_lowercase())
}

// Phoenix registers the name embedded in the font, which may differ from
// the CSS alias. Prefer the typographic family to the legacy family.
fn embedded_family(bytes: &[u8]) -> Option<String> {
    let short = |data: &[u8], at: usize| Some(u16::from_be_bytes(data.get(at..at + 2)?.try_into().ok()?) as usize);
    let offset = |data: &[u8], at: usize| Some(u32::from_be_bytes(data.get(at..at + 4)?.try_into().ok()?) as usize);
    let record = bytes
        .get(12..)?
        .as_chunks::<16>()
        .0
        .iter()
        .take(short(bytes, 4)?)
        .find(|r| &r[..4] == b"name")?;
    let table = bytes.get(offset(record, 8)?..)?.get(..offset(record, 12)?)?;
    let strings = table.get(short(table, 4)?..)?;
    let names = table.get(6..)?.as_chunks::<12>().0.iter().take(short(table, 2)?);
    let mut legacy = None;
    for name in names {
        let kind = short(name, 6)?;
        let len = short(name, 8)?;
        if !matches!(kind, 1 | 16)
            || !matches!(short(name, 0)?, 0 | 3)
            || len > MAX_FONT_FAMILY_BYTES * 2
            || !len.is_multiple_of(2)
        {
            continue;
        }
        let text = strings.get(short(name, 10)?..)?.get(..len)?;
        let units = text.as_chunks::<2>().0.iter().copied().map(u16::from_be_bytes);
        let Ok(value) = char::decode_utf16(units).collect::<Result<String, _>>() else {
            continue;
        };
        if value.is_empty() || value.len() > MAX_FONT_FAMILY_BYTES || value.chars().any(char::is_control) {
            continue;
        }
        if kind == 16 {
            return Some(value);
        }
        legacy.get_or_insert(value);
    }
    legacy
}

fn ensure_font_face_registered(rule: styles::FontFaceRule, active: &mut HashMap<String, FaceName>) {
    use sha2::{Digest, Sha256};
    let mut remote_urls = Vec::new();
    let mut local_alias = None;
    for source in rule.sources {
        match source {
            styles::FontFaceSource::Remote(url) => remote_urls.push(url),
            styles::FontFaceSource::Local(local) => {
                local_alias.get_or_insert(local);
            }
        }
    }
    let family = rule.family;
    if remote_urls.is_empty() {
        if let Some(local) = local_alias {
            active.insert(family.to_ascii_lowercase(), FaceName::Local(local));
        }
        return;
    }
    let mut digest = Sha256::new();
    for url in &remote_urls {
        digest.update(url.as_bytes());
        digest.update([0]);
    }
    let checksum: String = digest.finalize().iter().map(|byte| format!("{byte:02x}")).collect();
    let key = format!("face-{checksum}");
    active.insert(family.to_ascii_lowercase(), FaceName::Remote(key.clone()));
    if !reserve_family(&key) {
        return;
    }
    let retry = key.clone();
    let spawned = std::thread::Builder::new()
        .name("equicord-font-face".to_owned())
        .spawn(move || {
            let dir = crate::home().join("fonts").join(&key);
            let mut files = Vec::new();
            let mut name = None;
            if std::fs::create_dir_all(&dir).is_ok() {
                for (idx, url) in remote_urls.iter().take(MOST_FONT_FILES).enumerate() {
                    let path = dir.join(format!("face-{idx}.ttf"));
                    let bytes = read_font_file(&path).ok().flatten().or_else(|| {
                        let bytes = crate::api::rest::download_https(url)
                            .filter(|b| b.len() <= MAX_FONT_FILE_BYTES && is_font_data(b))?;
                        std::fs::write(&path, &bytes).ok()?;
                        Some(bytes)
                    });
                    let Some(bytes) = bytes else { continue };
                    name = name.or_else(|| embedded_family(&bytes));
                    files.push(path);
                }
            }
            let queued = !files.is_empty() && queue_font_files(files);
            let alias = if queued { name } else { local_alias };
            if let Some(alias) = alias {
                FONT_ALIASES
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .registered
                    .insert(key, alias);
                ALIAS_REVISION.fetch_add(1, Ordering::Release);
                request_font_refresh();
            } else if !queued {
                trace_path("font-face download failed");
            }
        });
    if let Err(error) = spawned {
        if let Some(registered) = FONT_REGISTERED.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            registered.remove(&retry);
        }
        crate::log(&format!("FontLoader: could not start @font-face download: {error}"));
    }
}

fn ensure_google_font_registered(family: String) {
    if is_builtin_font_family(&family)
        || is_ui_font(&family)
        || is_code_font(&family)
        || is_icon_font(&family)
        || is_emoji_font(&family)
    {
        return;
    }
    if FONT_ALIASES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .active
        .contains_key(&family.to_ascii_lowercase())
    {
        return;
    }
    if is_font_failed(&family) || !reserve_family(&family) {
        return;
    }
    let retry_family = family.clone();
    let spawned = std::thread::Builder::new()
        .name("equicord-font-loader".to_owned())
        .spawn(move || {
            let registered = (|| {
                let dir = crate::home().join("fonts").join(
                    family
                        .chars()
                        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
                        .collect::<String>(),
                );
                if let Err(error) = std::fs::create_dir_all(&dir) {
                    crate::log(&format!("FontLoader: cannot create {}: {error}", dir.display()));
                    return false;
                }
                let mut ttf_files: Vec<std::path::PathBuf> = std::fs::read_dir(&dir)
                    .ok()
                    .into_iter()
                    .flatten()
                    .flatten()
                    .map(|e| e.path())
                    .filter(|p| p.extension().is_some_and(|e| e == "ttf" || e == "otf"))
                    .take(MOST_FONT_FILES)
                    .collect();
                if ttf_files.is_empty() {
                    let encoded: String = family
                        .bytes()
                        .map(|b| match b {
                            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' => (b as char).to_string(),
                            b' ' => "+".to_owned(),
                            _ => format!("%{:02X}", b),
                        })
                        .collect();
                    let faces = google_faces(&encoded, font_stylesheet);
                    for (idx, url) in faces.iter().enumerate() {
                        let ext = if url.ends_with(".otf") { "otf" } else { "ttf" };
                        let dest = dir.join(format!("face-{idx}.{ext}"));
                        if let Some(bytes) = download_font_face(url) {
                            if std::fs::write(&dest, bytes).is_ok() {
                                ttf_files.push(dest);
                            }
                        } else {
                            crate::log(&format!("FontLoader: rejected invalid or oversized font from {url}"));
                        }
                    }
                }
                queue_font_files(ttf_files)
            })();
            if !registered {
                crate::log(&format!(
                    "FontLoader: no usable font faces were registered for {family}"
                ));
                mark_font_failed(&family, true);
                if let Some(registered) = FONT_REGISTERED.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
                    registered.remove(&family.to_ascii_lowercase());
                }
            } else {
                mark_font_failed(&family, false);
            }
        });
    if let Err(error) = spawned {
        if let Some(registered) = FONT_REGISTERED.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            registered.remove(&retry_family.to_ascii_lowercase());
        }
        crate::log(&format!("FontLoader: could not start font download: {error}"));
    }
}

// The FontLoader plugin is the user's own choice, so it wins over a theme's fonts.
fn sync_font_loader_state() {
    sync_palette(styles::active_palette_for_mode(styles::host_light_mode()));
}

fn sync_palette(theme: styles::ThemePalette) {
    let mut active = HashMap::new();
    // A style refresh can also come from an unrelated plugin. Keep failed
    // downloads deduplicated and still let native lookups find installed fonts.
    let faces = theme.font_faces;
    for rule in faces.iter().take(MOST_FONT_FAMILIES).cloned() {
        ensure_font_face_registered(rule, &mut active);
    }
    let aliases_changed = {
        let mut names = FONT_ALIASES.lock().unwrap_or_else(|e| e.into_inner());
        let changed = names.active != active;
        names.active = active;
        if changed {
            ALIAS_REVISION.fetch_add(1, Ordering::Release);
        }
        changed
    };
    let plugin = settings_model::get_or("plugins.FontLoader.enabled", false)
        .then(|| settings_model::value("plugins.FontLoader.selectedFont"))
        .flatten()
        .and_then(|v| v.as_str().map(str::trim).map(str::to_owned))
        .filter(|family| !family.is_empty());
    let on_code = settings_model::get_or("plugins.FontLoader.applyOnCodeBlocks", false);
    let ui_stack = plugin.clone().map(|family| vec![family]).unwrap_or(theme.font_ui_stack);
    let code_stack = plugin
        .filter(|_| on_code)
        .map(|family| vec![family])
        .unwrap_or(theme.font_code_stack);
    let ui_changed = publish_stack(&UI_STACK, &ui_stack);
    let code_changed = publish_stack(&CODE_STACK, &code_stack);

    let ui_primary = ui_stack.first().cloned();
    let code_primary = code_stack.first().cloned();
    let slots = [&FONT_LOADER_FAMILY, &FONT_LOADER_CODE_FAMILY];
    let before = slots.map(|slot| slot.load(Ordering::Acquire));
    for (slot, stack, primary) in [
        (&FONT_LOADER_FAMILY, &ui_stack, ui_primary),
        (&FONT_LOADER_CODE_FAMILY, &code_stack, code_primary),
    ] {
        for family in stack.iter().take(MOST_FONT_FAMILIES) {
            if !faces.iter().any(|rule| rule.family.eq_ignore_ascii_case(family)) {
                ensure_google_font_registered(family.clone());
            }
        }
        match primary {
            Some(family) => {
                if publish_font_family(slot, &family).is_err() {
                    slot.store(std::ptr::null_mut(), Ordering::Release);
                }
            }
            None => slot.store(std::ptr::null_mut(), Ordering::Release),
        }
    }
    let after = slots.map(|slot| slot.load(Ordering::Acquire));
    refresh_theme_font_active();
    if ui_changed || code_changed || aliases_changed || before != after {
        request_font_refresh();
    }
}

fn invalidate_font_cache() {
    let (text_system, add_fonts) = (
        TEXT_SYSTEM.load(Ordering::Acquire),
        FONT_ADD_FONTS.load(Ordering::Acquire),
    );
    if text_system.is_null() || add_fonts == 0 || !FONT_CACHE_DIRTY.swap(false, Ordering::AcqRel) {
        return;
    }
    // Windows keep the font ids they resolved until add_fonts bumps the text system's generation.
    // SAFETY: `add_fonts` is `TextSystem::add_fonts(&self, Vec<Cow<'static, [u8]>>)`, which takes its locks
    // itself, and an empty Vec owns no buffer. The registration wrapper captured the app TextSystem.
    unsafe {
        let add_fonts: extern "C-unwind" fn(*const c_void, *mut NativeFontList) -> *mut c_void =
            std::mem::transmute(add_fonts);
        let mut empty = NativeFontList {
            capacity: 0,
            data: std::ptr::dangling_mut(),
            length: 0,
        };
        if !add_fonts(text_system, &mut empty).is_null() {
            crate::log("FontLoader: TextSystem::add_fonts rejected the empty generation update");
        }
    }
}

pub fn theme_changed() {
    if theme_fonts_disabled() {
        FONT_LOADER_FAMILY.store(std::ptr::null_mut(), Ordering::Release);
        FONT_LOADER_CODE_FAMILY.store(std::ptr::null_mut(), Ordering::Release);
        refresh_theme_font_active();
        return;
    }
    if SETTINGS_LISTENER.load(Ordering::Acquire) {
        sync_font_loader_state();
    }
}

static TRACE: std::sync::OnceLock<std::sync::mpsc::SyncSender<String>> = std::sync::OnceLock::new();

fn start_trace() {
    if std::env::var_os("EQUICORD_TRACE_FONTS").as_deref() != Some(std::ffi::OsStr::new("1")) {
        return;
    }
    let (tx, rx) = std::sync::mpsc::sync_channel::<String>(64);
    if std::thread::Builder::new()
        .name("equicord-font-trace".into())
        .spawn(move || {
            for event in rx {
                crate::log(&format!("FontLoader: {event}"));
            }
        })
        .is_ok()
    {
        let _ = TRACE.set(tx);
    }
}

fn trace(budget: &AtomicUsize, event: impl FnOnce() -> String) {
    if let Some(tx) = TRACE.get()
        && budget
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_sub(1))
            .is_ok()
    {
        let _ = tx.try_send(event());
    }
}

pub(crate) fn trace_path(path: &'static str) {
    static PATHS: LazyLock<Mutex<HashSet<&'static str>>> = LazyLock::new(Mutex::default);
    if let Some(tx) = TRACE.get()
        && let Ok(mut seen) = PATHS.try_lock()
        && seen.len() < 32
        && seen.insert(path)
    {
        let _ = tx.try_send(format!("path={path}"));
    }
}

fn trace_request(family: &str, next: Option<&str>) {
    static REQUESTS: AtomicUsize = AtomicUsize::new(96);
    trace(&REQUESTS, || {
        if let Some(next) = next {
            return format!("requested={family:?} replacement={next:?}");
        }
        let reason = if is_emoji_font(family) || is_icon_font(family) {
            "icon or emoji"
        } else if is_code_font(family) {
            "code"
        } else {
            "no matching override"
        };
        format!("requested={family:?} skipped={reason}")
    });
}

fn trace_resolution(family: &str, id: usize) {
    static RESOLVED: AtomicUsize = AtomicUsize::new(96);
    trace(&RESOLVED, || format!("selected={family:?} FontId={id}"));
}

pub fn start() {
    start_trace();
    ensure_font_settings_listener();
    theme_changed();
}

fn ensure_font_settings_listener() {
    if SETTINGS_LISTENER
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_ok()
    {
        settings_model::on_change(on_font_loader_setting_change);
    }
}

fn theme_fonts_disabled() -> bool {
    static OFF: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *OFF.get_or_init(|| std::env::var_os("EQUICORD_DISABLE_THEME_FONTS").as_deref() == Some(std::ffi::OsStr::new("1")))
}

#[cfg(test)]
fn theme_font_sync_enabled(disable: Option<&std::ffi::OsStr>) -> bool {
    disable != Some(std::ffi::OsStr::new("1"))
}

fn on_font_loader_setting_change(path: &str) {
    if path.starts_with("plugins.FontLoader.") {
        theme_changed();
        gpui::redraw_workspace();
    }
}

unsafe fn copy_family(slot: *const u8) -> Option<[u8; 24]> {
    // SAFETY: the caller provides a live SharedString. Skip uninitialized padding in all variants.
    let tag = unsafe { slot.read() };
    let range = match tag {
        0..=23 => 1..1 + usize::from(tag),
        24 | 25 => 8..24,
        _ => return None,
    };
    let mut raw = [0; 24];
    raw[0] = tag;
    // SAFETY: only the initialized payload selected by the tag is copied.
    unsafe { std::ptr::copy_nonoverlapping(slot.add(range.start), raw.as_mut_ptr().add(range.start), range.len()) };
    Some(raw)
}

fn read_gpui_shared_str(raw: &[u8; 24]) -> Option<&str> {
    let tag = raw[0];
    let len = usize::from(tag);
    (len <= 23).then(|| std::str::from_utf8(&raw[1..1 + len]).ok())?
}

pub(crate) fn gpui_inline_shared_str(family: &str) -> Option<[u8; 24]> {
    let family = family.as_bytes();
    if family.len() > MOST_FONT_FAMILY_BYTES {
        return None;
    }
    let mut raw = [0; 24];
    raw[0] = family.len() as u8;
    raw[1..1 + family.len()].copy_from_slice(family);
    Some(raw)
}

pub(crate) fn gpui_shared_str(family: &str) -> Option<[u8; 24]> {
    if let Some(inline) = gpui_inline_shared_str(family) {
        return Some(inline);
    }
    if family.len() > MAX_FONT_FAMILY_BYTES {
        return None;
    }
    Some(static_family(CSS_FAMILY_NAMES.get(family).ok()?))
}

fn static_family(interned: &'static str) -> [u8; 24] {
    let mut raw = [0u8; 24];
    raw[0] = 0x18;
    raw[8..16].copy_from_slice(&(interned.as_ptr() as usize).to_le_bytes());
    raw[16..24].copy_from_slice(&interned.len().to_le_bytes());
    raw
}

pub(crate) fn ensure_css_font_registered(family: &str) {
    if SETTINGS_LISTENER.load(Ordering::Acquire) && !theme_fonts_disabled() {
        ensure_google_font_registered(family.to_owned());
    }
}

pub(crate) unsafe fn apply_css_family(slot: *mut u8, stack: &[String]) {
    if theme_fonts_disabled() {
        return;
    }
    // SAFETY: the initialized tag is readable even when the optional family is absent.
    let raw = unsafe { copy_family(slot) };
    // SAFETY: the caller holds the native style throughout this write.
    if raw.is_none() && unsafe { slot.read() } != u8::MAX {
        return;
    }
    let original = raw.map(original_family);
    if let Some(original) = original {
        let Some(current) = readable_family(&original) else {
            return;
        };
        if is_icon_font(current) || is_emoji_font(current) || is_code_font(current) {
            return;
        }
    }
    let Some(chosen) = select_from_stack(stack).or_else(|| stack.first().map(String::as_str)) else {
        return;
    };
    let name = resolve_alias_or_self(chosen);
    let shared = if let Some(original) = original.filter(|raw| raw[0] != 0) {
        let Some(marked) = scoped_family(original, &name, stack) else {
            return;
        };
        marked
    } else {
        let Some(shared) = gpui_shared_str(&name) else { return };
        shared
    };
    // SAFETY: no Arc variant reaches this write. Inline and static variants own no storage.
    unsafe { slot.cast::<[u8; 24]>().write_unaligned(shared) };
}

fn is_builtin_font_family(family: &str) -> bool {
    BUILTIN_FONT_FAMILIES
        .iter()
        .any(|builtin| family.eq_ignore_ascii_case(builtin))
}

fn requeue_fonts(fonts: Vec<Vec<u8>>) {
    let mut pending = FONT_PENDING.lock().unwrap_or_else(|e| e.into_inner());
    let mut pending_bytes: usize = pending.iter().map(Vec::len).sum();
    for bytes in fonts {
        if pending_bytes + bytes.len() > MAX_PENDING_FONT_BYTES {
            crate::log(&format!(
                "FontLoader: pending fonts exceed {MAX_PENDING_FONT_BYTES} bytes"
            ));
            break;
        }
        pending_bytes += bytes.len();
        pending.push(bytes);
    }
    if !pending.is_empty() {
        FONT_PENDING_READY.store(true, Ordering::Release);
    }
}

fn install_pending_fonts(text_system: *const c_void) -> bool {
    let add_fonts = FONT_ADD_FONTS.load(Ordering::Acquire);
    let alloc = FONT_ALLOC.load(Ordering::Acquire);
    if text_system.is_null() || add_fonts == 0 || alloc == 0 || !FONT_PENDING_READY.swap(false, Ordering::AcqRel) {
        return false;
    }
    let mut fonts = std::mem::take(&mut *FONT_PENDING.lock().unwrap_or_else(|e| e.into_inner()));
    fonts.retain(|bytes| !bytes.is_empty());
    if fonts.is_empty() {
        return false;
    }
    let Some(list_bytes) = fonts.len().checked_mul(std::mem::size_of::<Cow<'static, [u8]>>()) else {
        crate::log("FontLoader: font list size overflowed");
        requeue_fonts(fonts);
        return false;
    };
    // SAFETY: both functions were located in Phoenix's font registration path. The native allocator creates
    // every buffer, and the headers are transferred to TextSystem::add_fonts for destruction.
    unsafe {
        let alloc: extern "C" fn(usize, usize) -> *mut u8 = std::mem::transmute(alloc);
        let add_fonts: extern "C-unwind" fn(*const c_void, *mut NativeFontList) -> *mut c_void =
            std::mem::transmute(add_fonts);
        let list = alloc(list_bytes, NATIVE_FONT_ENTRY_ALIGN).cast::<NativeBuffer<u8>>();
        if list.is_null() {
            crate::log("FontLoader: Phoenix could not allocate the font list");
            requeue_fonts(fonts);
            return false;
        }
        let mut count = 0;
        let mut failed_at = None;
        for (index, bytes) in fonts.iter().enumerate() {
            let data = alloc(bytes.len(), 1);
            if data.is_null() {
                failed_at = Some(index);
                break;
            }
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), data, bytes.len());
            list.add(count).write(NativeBuffer {
                capacity: bytes.len(),
                data,
                length: bytes.len(),
            });
            count += 1;
        }
        let mut owned = NativeFontList {
            capacity: fonts.len(),
            data: list,
            length: count,
        };
        let accepted = add_fonts(text_system, &mut owned).is_null();
        static BATCHES: AtomicUsize = AtomicUsize::new(32);
        trace(&BATCHES, || format!("add_fonts count={count} accepted={accepted}"));
        if !accepted {
            crate::log("FontLoader: TextSystem::add_fonts rejected downloaded fonts");
        }
        if let Some(index) = failed_at {
            crate::log("FontLoader: Phoenix could not allocate a font buffer; retrying the remaining fonts");
            requeue_fonts(fonts.into_iter().skip(index).collect());
        }
        accepted
    }
}

#[derive(Clone, Copy, PartialEq)]
struct FamilyPlan<'a> {
    ui: Option<&'a str>,
    code: Option<&'a str>,
}

fn is_emoji_font(family: &str) -> bool {
    family.as_bytes().windows(5).any(|s| s.eq_ignore_ascii_case(b"emoji"))
}

fn is_icon_font(family: &str) -> bool {
    [
        "icon",
        "symbol",
        "fluent",
        "mdl2",
        "glyph",
        "awesome",
        "lucide",
        "codicon",
        "nerd",
        "wingdings",
        "webdings",
    ]
    .iter()
    .any(|pat| {
        family
            .as_bytes()
            .windows(pat.len())
            .any(|s| s.eq_ignore_ascii_case(pat.as_bytes()))
    })
}

fn is_code_font(family: &str) -> bool {
    CODE_FONT_FAMILIES.iter().any(|name| family.eq_ignore_ascii_case(name))
}

fn is_ui_font(family: &str) -> bool {
    family.is_empty()
        || family.eq_ignore_ascii_case("ggsans")
        || UI_FONT_FAMILIES.iter().any(|name| family.eq_ignore_ascii_case(name))
}

/// The next family for one computed style or `resolve_font` call, or `None` when the bytes should stay.
/// Emoji, icon, and stock monospace names stay put unless a code family is published.
fn replacement<'a>(family: &str, plan: &FamilyPlan<'a>) -> Option<&'a str> {
    if is_emoji_font(family) || is_icon_font(family) {
        return None;
    }
    if plan.ui.is_some_and(|ui| family.eq_ignore_ascii_case(ui))
        || plan.code.is_some_and(|code| family.eq_ignore_ascii_case(code))
    {
        return None;
    }
    if is_code_font(family) {
        return plan.code;
    }
    if is_ui_font(family) {
        return plan.ui;
    }
    None
}

fn load_published(slot: &AtomicPtr<&'static str>) -> Option<&'static str> {
    let cell = slot.load(Ordering::Acquire);
    if cell.is_null() {
        None
    } else {
        // SAFETY: the slot holds a leaked `&'static &'static str` published with Release, or null.
        Some(unsafe { *cell })
    }
}

fn current_plan() -> FamilyPlan<'static> {
    FamilyPlan {
        ui: load_published(&FONT_LOADER_FAMILY),
        code: load_published(&FONT_LOADER_CODE_FAMILY),
    }
}

fn refresh_theme_font_active() {
    // Cached copies can still contain marked styles after a theme is disabled.
    if !FONT_LOADER_FAMILY.load(Ordering::Acquire).is_null()
        || !FONT_LOADER_CODE_FAMILY.load(Ordering::Acquire).is_null()
    {
        THEME_FONT_ACTIVE.store(true, Ordering::Release);
    }
}

/// Inline text, or a `&'static str`. `Arc<str>` (tag `0x19`) is left alone in `Style` so its count is not leaked.
fn readable_family(raw: &[u8; 24]) -> Option<&str> {
    match raw[0] {
        tag if tag < 0x18 => read_gpui_shared_str(raw),
        0x18 => {
            let ptr = usize::from_le_bytes(raw[8..16].try_into().ok()?);
            let len = usize::from_le_bytes(raw[16..24].try_into().ok()?);
            if ptr == 0 || len == 0 || len > MAX_FONT_FAMILY_BYTES {
                return None;
            }
            // SAFETY: tag `0x18` is GPUI's `&'static str`. The caller holds a live `SharedString`,
            // and the length is capped before the slice is built.
            let bytes = unsafe { std::slice::from_raw_parts(ptr as *const u8, len) };
            std::str::from_utf8(bytes).ok()
        }
        _ => None,
    }
}

/// Like `readable_family`, also reading `Arc<str>` (tag `0x19`) for `resolve_font_detour`,
/// which borrows the original family without replacing it.
fn readable_family_in_detour(raw: &[u8; 24]) -> Option<&str> {
    if raw[0] == 0x19 {
        let ptr = usize::from_le_bytes(raw[8..16].try_into().ok()?);
        let len = usize::from_le_bytes(raw[16..24].try_into().ok()?);
        if ptr == 0 || len == 0 || len > MAX_FONT_FAMILY_BYTES {
            return None;
        }
        // SAFETY: tag `0x19` is GPUI's `Arc<str>` where `ArcInner` has a 16-byte refcount header
        // followed by the UTF-8 bytes; the caller holds a live `&Font` across the detour.
        let bytes = unsafe { std::slice::from_raw_parts((ptr as *const u8).add(16), len) };
        return std::str::from_utf8(bytes).ok();
    }
    readable_family(raw)
}

// A cached style can skip several themes. Give each (original, replacement) its own static
// string so copies retain the original face even when UI and code share a replacement.
#[derive(Default)]
struct ComputedFamilies {
    originals: HashMap<[u8; 24], [u8; 24]>,
    replacements: HashMap<[u8; 24], HashMap<&'static str, [u8; 24]>>,
    scoped: HashMap<[u8; 24], (u64, FontStack)>,
    by_stack: HashMap<[u8; 24], HashMap<Vec<String>, [u8; 24]>>,
}

static COMPUTED: LazyLock<Mutex<ComputedFamilies>> = LazyLock::new(Mutex::default);

fn original_family(raw: [u8; 24]) -> [u8; 24] {
    if raw[0] != 0x18 {
        return raw;
    }
    COMPUTED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .originals
        .get(&raw)
        .copied()
        .unwrap_or(raw)
}

fn scoped_family(original: [u8; 24], name: &str, stack: &[String]) -> Option<[u8; 24]> {
    if name.is_empty() || name.len() > MAX_FONT_FAMILY_BYTES || stack.len() > MOST_FONT_FAMILIES {
        return None;
    }
    let revision = styles::theme_revision();
    let mut families = COMPUTED.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(&raw) = families.by_stack.get(&original).and_then(|names| names.get(stack))
        && readable_family(&raw) == Some(name)
    {
        families.scoped.get_mut(&raw)?.0 = revision;
        return Some(raw);
    }
    if families.originals.len() >= MOST_FONT_FAMILIES * MOST_FONT_FAMILIES {
        return None;
    }
    let interned: FontStack = stack
        .iter()
        .map(|name| CSS_FAMILY_NAMES.get(name))
        .collect::<Result<_, _>>()
        .ok()?;
    let raw = static_family(Box::leak(name.into()));
    families.originals.insert(raw, original);
    families
        .by_stack
        .entry(original)
        .or_default()
        .insert(stack.to_vec(), raw);
    families.scoped.insert(raw, (revision, interned));
    THEME_FONT_ACTIVE.store(true, Ordering::Release);
    Some(raw)
}

fn computed_family(original: [u8; 24], name: &str) -> Option<[u8; 24]> {
    if name.is_empty() || name.len() > MAX_FONT_FAMILY_BYTES || readable_family(&original).is_none() {
        return None;
    }
    let mut families = COMPUTED.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(raw) = families.replacements.get(&original).and_then(|names| names.get(name)) {
        return Some(*raw);
    }
    if families.originals.len() >= MOST_FONT_FAMILIES * MOST_FONT_FAMILIES {
        return None;
    }
    let name: &'static str = Box::leak(name.into());
    let raw = static_family(name);
    families.replacements.entry(original).or_default().insert(name, raw);
    families.originals.insert(raw, original);
    Some(raw)
}

fn planned_family<'a>(family: &str, plan: &FamilyPlan<'a>, restored: bool) -> Option<&'a str> {
    // The saved face is authoritative even when a previous theme used the same name.
    if restored && is_code_font(family) {
        return plan.code;
    }
    if restored && is_ui_font(family) {
        return plan.ui;
    }
    replacement(family, plan)
}

fn styled_family(raw: [u8; 24], plan: &FamilyPlan<'static>) -> Option<[u8; 24]> {
    #[derive(Clone, Copy)]
    struct LastFamily {
        raw: [u8; 24],
        plan: FamilyPlan<'static>,
        revision: usize,
        result: Option<[u8; 24]>,
    }
    thread_local! {
        static LAST: std::cell::Cell<Option<LastFamily>> = const { std::cell::Cell::new(None) };
    }
    // Only inline (`< 0x18`) and `'static` (`0x18`) strings have stable representations; `Arc<str>` (`0x19`)
    // pointers can be freed and reused.
    let cacheable = raw[0] <= 0x18;
    let revision = ALIAS_REVISION.load(Ordering::Acquire);
    if cacheable
        && let Some(last) = LAST.get()
        && last.raw == raw
        && last.plan == *plan
        && last.revision == revision
    {
        return last.result;
    }
    let original = original_family(raw);
    let result = readable_family(&original).and_then(|family| {
        let Some(next) = planned_family(family, plan, original != raw) else {
            return (original != raw).then_some(original);
        };
        Some(computed_family(original, &resolve_alias_or_self(next)).unwrap_or(original))
    });
    if cacheable {
        LAST.set(Some(LastFamily {
            raw,
            plan: *plan,
            revision,
            result,
        }));
    }
    result
}

/// Write the theme family into one computed `TextStyle` when that field is a 24-byte `SharedString`.
pub(crate) fn apply_computed_font(style: *mut u8, offset: usize) {
    if style.is_null() || !THEME_FONT_ACTIVE.load(Ordering::Acquire) || theme_fonts_disabled() {
        return;
    }
    if crate::components::theme_engine::stock_overlay() {
        return;
    }
    // SAFETY: `offset` is the computed-style destination located from the font-family copy,
    // and `style` is the resolver's initialized output.
    let Some(raw) = (unsafe { copy_family(style.add(offset)) }) else {
        return;
    };
    trace_path("computed style");
    let Some(shared) = styled_family(raw, &current_plan()) else {
        return;
    };
    if shared == raw {
        return;
    }
    // SAFETY: same field as the read. Inline/static storage owns no allocation, so replacing a static
    // name does not free it. Arc families never reach this write.
    unsafe { style.add(offset).cast::<[u8; 24]>().write_unaligned(shared) };
}

fn resolve_alias_or_self(family: &str) -> Cow<'_, str> {
    let names = FONT_ALIASES.lock().unwrap_or_else(|e| e.into_inner());
    if names.active.is_empty() {
        return Cow::Borrowed(family);
    }
    match names.active.get(&family.to_ascii_lowercase()) {
        Some(FaceName::Local(name)) => Cow::Owned(name.clone()),
        Some(FaceName::Remote(key)) => names
            .registered
            .get(key)
            .cloned()
            .map_or(Cow::Borrowed(family), Cow::Owned),
        None => Cow::Borrowed(family),
    }
}

fn stack_for_replacement(next: &str, plan: &FamilyPlan<'_>) -> Option<FontStack> {
    let source = if plan.ui == Some(next) {
        &UI_STACK
    } else if plan.code == Some(next) {
        &CODE_STACK
    } else {
        return None;
    };
    let stack = source.lock().unwrap_or_else(|e| e.into_inner());
    (stack.first() == Some(&next)).then(|| Arc::clone(&stack))
}

pub(crate) fn flush_pending_fonts() {
    if FONT_PENDING_READY.load(Ordering::Acquire) {
        let text_system = TEXT_SYSTEM.load(Ordering::Acquire);
        // A successful batch already clears the resolver cache and advances the window generation.
        let dirty = FONT_CACHE_DIRTY.swap(false, Ordering::AcqRel);
        if install_pending_fonts(text_system) {
            gpui::redraw_workspace();
            return;
        }
        if dirty {
            FONT_CACHE_DIRTY.store(true, Ordering::Release);
        }
    }
    if FONT_CACHE_DIRTY.load(Ordering::Acquire) {
        invalidate_font_cache();
    }
}

// Win64 returns this pair through a hidden first argument. SysV uses two registers.
#[repr(C)]
#[derive(Clone, Copy)]
struct FontResult {
    tag: usize,
    id: std::mem::MaybeUninit<usize>,
}

impl FontResult {
    fn font_id(self) -> Option<usize> {
        // SAFETY: the successful result stores both words. Failure initializes only the tag.
        (self.tag == 1).then(|| unsafe { self.id.assume_init() })
    }
}

type ResolveFont = extern "C-unwind" fn(*const c_void, *const NativeFont) -> FontResult;

#[repr(C, align(8))]
struct NativeFont {
    family: [u8; 24],
    attributes: [std::mem::MaybeUninit<u8>; 24],
}

impl NativeFont {
    unsafe fn with_family(original: *const Self, family: [u8; 24]) -> Self {
        // SAFETY: the resolver borrows the font for this call. Copy the opaque tail including
        // padding without taking ownership of its features or fallback list.
        let attributes = unsafe { (&raw const (*original).attributes).read() };
        Self { family, attributes }
    }
}

unsafe fn resolve_candidates(
    resolve: ResolveFont,
    text_system: *const c_void,
    original: *const NativeFont,
    candidates: &[&str],
) -> Option<FontResult> {
    let lookup = |family| {
        // SAFETY: the caller keeps the source font alive across each synchronous lookup.
        let scratch = unsafe { NativeFont::with_family(original, family) };
        resolve(text_system, &scratch)
    };
    let mut missing = None;
    for &candidate in candidates {
        let name = resolve_alias_or_self(candidate);
        let Some(shared) = gpui_shared_str(&name) else { continue };
        let result = lookup(shared);
        let Some(id) = result.font_id() else {
            trace_path("missing font");
            continue;
        };
        if !is_builtin_font_family(candidate) {
            let fallback = missing.get_or_insert_with(|| {
                lookup(gpui_inline_shared_str(SENTINEL_MISSING_FONT).unwrap_or_default()).font_id()
            });
            if *fallback == Some(id) {
                trace_path("native fallback");
                continue;
            }
        }
        trace_resolution(&name, id);
        return Some(result);
    }
    None
}

unsafe fn themed_font(
    resolve: ResolveFont,
    text_system: *const c_void,
    font: *const NativeFont,
    plan: &FamilyPlan<'_>,
) -> Option<FontResult> {
    let (replacement, original) = std::panic::catch_unwind(|| {
        // SAFETY: the validated font starts with a live SharedString.
        let raw = unsafe { copy_family(font.cast()) }?;
        let original = original_family(raw);
        let family = readable_family_in_detour(&original)?;
        if original != raw
            && let Some((revision, stack)) = COMPUTED
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .scoped
                .get(&raw)
                .cloned()
            && revision == styles::theme_revision()
        {
            let first = *stack.first()?;
            trace_request(family, Some(first));
            return Some((Some((first, Some(stack))), Some(original)));
        }
        let next = planned_family(family, plan, original != raw).or_else(|| {
            [plan.ui, plan.code]
                .into_iter()
                .flatten()
                .find(|&primary| primary.eq_ignore_ascii_case(family))
        });
        trace_request(family, next);
        Some((
            next.map(|name| (name, stack_for_replacement(name, plan))),
            (original != raw).then_some(original),
        ))
    })
    .ok()
    .flatten()?;
    if let Some((next, stack)) = replacement {
        let single = [next];
        let candidates = stack.as_deref().unwrap_or(&single);
        // SAFETY: the caller's borrow remains live and the trampoline receives only borrowed copies.
        if let Some(result) = unsafe { resolve_candidates(resolve, text_system, font, candidates) } {
            return Some(result);
        }
    }
    let original = original?;
    // SAFETY: this is the inline or static family saved before the computed style was changed.
    let scratch = unsafe { NativeFont::with_family(font, original) };
    Some(resolve(text_system, &scratch))
}

fn active_for(text_system: *const c_void, font: *const NativeFont) -> bool {
    THEME_FONT_ACTIVE.load(Ordering::Acquire)
        && !font.is_null()
        && !text_system.is_null()
        && !theme_fonts_disabled()
        && !crate::components::theme_engine::stock_overlay()
}

extern "C-unwind" fn resolve_font_detour(text_system: *const c_void, font: *const NativeFont) -> FontResult {
    // SAFETY: the pair-returning entry was validated and its trampoline was published first.
    let resolve: ResolveFont = unsafe { std::mem::transmute(RESOLVE_FONT_TRAMP.load(Ordering::Acquire)) };
    if active_for(text_system, font) {
        trace_path("resolve_font");
        // SAFETY: the native call borrows both arguments for the duration of resolution.
        if let Some(result) = unsafe { themed_font(resolve, text_system, font, &current_plan()) } {
            return result;
        }
    }
    resolve(text_system, font)
}

#[cfg(all(windows, target_arch = "x86_64"))]
extern "C-unwind" fn font_id_detour(text_system: *const c_void, font: *const NativeFont) -> usize {
    if active_for(text_system, font) {
        trace_path("font_id");
        // SAFETY: both entries forward these borrows into the same fallback function.
        // Probe through the pair trampoline so a failed lookup never unwraps an absent id.
        let resolve: ResolveFont = unsafe { std::mem::transmute(RESOLVE_FONT_TRAMP.load(Ordering::Acquire)) };
        // SAFETY: the caller keeps the source font alive across all synchronous probes.
        if let Some(id) =
            unsafe { themed_font(resolve, text_system, font, &current_plan()) }.and_then(FontResult::font_id)
        {
            return id;
        }
    }
    // SAFETY: the validated two-argument caller returns the unwrapped id in RAX.
    let original: extern "C-unwind" fn(*const c_void, *const NativeFont) -> usize =
        unsafe { std::mem::transmute(FONT_ID_TRAMP.load(Ordering::Acquire)) };
    original(text_system, font)
}

fn font_loader_enabled(disable: Option<&std::ffi::OsStr>) -> bool {
    disable != Some(std::ffi::OsStr::new("1"))
}

fn run_if_enabled(enabled: bool, disabled_status: &str, install: impl FnOnce() -> String) -> String {
    if enabled { install() } else { disabled_status.to_owned() }
}

struct InstallAttempt;

impl Drop for InstallAttempt {
    fn drop(&mut self) {
        INSTALLING.store(false, Ordering::Release);
    }
}

pub fn install(image: &Image) -> String {
    const EXPLICITLY_DISABLED: &str = "FontLoader: hook disabled by EQUICORD_DISABLE_FONT_LOADER=1";
    let disable = std::env::var_os("EQUICORD_DISABLE_FONT_LOADER");
    let enabled = font_loader_enabled(disable.as_deref());
    let hook = run_if_enabled(enabled, EXPLICITLY_DISABLED, || {
        if INSTALLED.load(Ordering::Acquire) {
            return "FontLoader: hook already installed".to_owned();
        }
        if INSTALLING
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return "FontLoader: hook installation already in progress".to_owned();
        }
        let _attempt = InstallAttempt;
        install_enabled(image)
    });
    let theme = install_theme_fonts(image);
    format!("{hook}; {theme}")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TextSystemSource {
    Argument(usize),
    Field {
        offset: usize,
    },
    /// `mov self, [argument+offset]` then `add self, 16` before `add_fonts`.
    Adjusted {
        argument: usize,
        offset: usize,
    },
}

fn install_theme_fonts(image: &Image) -> String {
    if theme_fonts_disabled() {
        return "theme fonts disabled by EQUICORD_DISABLE_THEME_FONTS=1".to_owned();
    }
    if image.arm64 {
        return "theme font registration is not available on ARM64".to_owned();
    }
    let found = match locate_font_registration(image) {
        Ok(found) => found,
        Err(error) => return format!("theme fonts: {error}"),
    };
    FONT_ADD_FONTS.store(found.add_fonts, Ordering::Release);
    FONT_ALLOC.store(found.alloc, Ordering::Release);
    match text_system_source(image, &found) {
        Ok(source) => match install_font_capture(image, found.wrapper, source) {
            Ok(()) => format!(
                "theme fonts: TextSystem::add_fonts at {:#x}",
                found.add_fonts - image.base
            ),
            Err(error) => format!(
                "theme fonts: add_fonts at {:#x}; capture unavailable: {error}",
                found.add_fonts - image.base
            ),
        },
        Err(error) => format!(
            "theme fonts: add_fonts at {:#x}; capture unavailable: {error}",
            found.add_fonts - image.base
        ),
    }
}

fn text_system_source(image: &Image, found: &FontRegistration) -> Result<TextSystemSource, String> {
    let abi = crate::utils::arguments::abi(image).map_err(|refusal| refusal.describe("theme fonts"))?;
    let (self_reg, incoming): (Register, &[Register]) = match abi {
        crate::utils::arguments::Abi::Win64 => (
            Register::RCX,
            &[Register::RCX, Register::RDX, Register::R8, Register::R9],
        ),
        crate::utils::arguments::Abi::SysV => (
            Register::RDI,
            &[
                Register::RDI,
                Register::RSI,
                Register::RDX,
                Register::RCX,
                Register::R8,
                Register::R9,
            ],
        ),
        crate::utils::arguments::Abi::Arm64 => {
            return Err("ARM64 font registration is not available".to_owned());
        }
    };
    let (start, end) = image
        .function_bounds(found.wrapper)
        .ok_or("font registration wrapper has no bounds")?;
    let bytes = image
        .read(start, end - start)
        .ok_or("font registration wrapper is unreadable")?;
    let code: Vec<Instruction> = Decoder::with_ip(64, bytes, start as u64, DecoderOptions::NONE)
        .into_iter()
        .collect();
    let calls: Vec<usize> = code
        .iter()
        .enumerate()
        .filter_map(|(index, ins)| {
            (ins.mnemonic() == Mnemonic::Call
                && ins.op0_kind() == OpKind::NearBranch64
                && ins.near_branch_target() as usize == found.add_fonts)
                .then_some(index)
        })
        .collect();
    if calls.is_empty() {
        return Err("add_fonts call is outside the registration wrapper".to_owned());
    }
    let proven: Vec<TextSystemSource> = calls
        .iter()
        .copied()
        .filter_map(|call| receiver_source(&code, call, self_reg, incoming, abi))
        .collect();
    if proven.len() == calls.len()
        && let Some(source) = proven.first().copied()
        && proven.iter().all(|next| *next == source)
    {
        return Ok(source);
    }
    Err("TextSystem receiver is not a unique argument or field".to_owned())
}

fn receiver_source(
    code: &[Instruction],
    call: usize,
    self_reg: Register,
    incoming: &[Register],
    abi: Abi,
) -> Option<TextSystemSource> {
    let mut forwarded = Vec::new();
    for (index, argument) in incoming.iter().enumerate() {
        if register_forwards_argument(code, call, self_reg, *argument, abi, 0) {
            forwarded.push(index);
        }
    }
    if let [index] = forwarded[..] {
        return Some(TextSystemSource::Argument(index));
    }
    let (write_at, write) = last_register_write(code, call, self_reg, abi)?;
    if let Some(source) = field_source(code, write_at, write, self_reg, incoming, abi, 0) {
        return Some(source);
    }
    if !adds_sixteen(write, self_reg) {
        return None;
    }
    let (load_at, load) = last_register_write(code, write_at, self_reg, abi)?;
    field_source(code, load_at, load, self_reg, incoming, abi, 0x10)
}

fn last_register_write(
    code: &[Instruction],
    before: usize,
    register: Register,
    abi: Abi,
) -> Option<(usize, &Instruction)> {
    code.iter()
        .take(before)
        .enumerate()
        .rev()
        .find(|(_, ins)| writes_register(ins, register, abi))
}

fn adds_sixteen(ins: &Instruction, register: Register) -> bool {
    if ins.op0_register() != register {
        return false;
    }
    if ins.mnemonic() == Mnemonic::Add
        && matches!(
            ins.op1_kind(),
            OpKind::Immediate8
                | OpKind::Immediate8to16
                | OpKind::Immediate8to32
                | OpKind::Immediate8to64
                | OpKind::Immediate16
                | OpKind::Immediate32
                | OpKind::Immediate32to64
                | OpKind::Immediate64
        )
    {
        return ins.immediate64() == 0x10;
    }
    ins.mnemonic() == Mnemonic::Lea
        && ins.memory_base() == register
        && ins.memory_index() == Register::None
        && ins.memory_displacement64() == 0x10
}

fn field_source(
    code: &[Instruction],
    write_at: usize,
    write: &Instruction,
    self_reg: Register,
    incoming: &[Register],
    abi: Abi,
    adjust: usize,
) -> Option<TextSystemSource> {
    if write.mnemonic() != Mnemonic::Mov
        || write.op0_register() != self_reg
        || write.op1_kind() != OpKind::Memory
        || write.memory_index() != Register::None
    {
        return None;
    }
    let offset = write.memory_displacement64() as usize;
    if !offset.is_multiple_of(8) || offset >= 0x400 {
        return None;
    }
    let base = write.memory_base();
    let mut forwarded = Vec::new();
    for (index, argument) in incoming.iter().enumerate() {
        if register_forwards_argument(code, write_at, base, *argument, abi, 0) {
            forwarded.push(index);
        }
    }
    let [argument] = forwarded[..] else {
        return None;
    };
    match adjust {
        0 if argument == 0 => Some(TextSystemSource::Field { offset }),
        0x10 => Some(TextSystemSource::Adjusted { argument, offset }),
        _ => None,
    }
}

fn install_font_capture(image: &Image, wrapper: usize, source: TextSystemSource) -> Result<(), String> {
    if image.arm64 {
        return Err("ARM64 capture is not installed".to_owned());
    }
    crate::utils::arguments::forwards(image, wrapper, 2)
        .map_err(|refusal| refusal.describe("font registration wrapper"))?;
    let (argument, field, adjust) = match source {
        TextSystemSource::Argument(index) => (index, usize::MAX, 0),
        TextSystemSource::Field { offset } => (0, offset, 0),
        TextSystemSource::Adjusted { argument, offset } => (argument, offset, 0x10),
    };
    CAPTURE_ARGUMENT.store(argument, Ordering::Release);
    CAPTURE_FIELD.store(field, Ordering::Release);
    CAPTURE_ADJUST.store(adjust, Ordering::Release);
    let detour = font_capture_detour as *const () as usize;
    // SAFETY: `forwards` proved the wrapper uses only register arguments. The Win64 detour
    // forwards four registers and the SysV detour forwards six, which is every register argument.
    unsafe { Hook::install(wrapper, detour, &CAPTURE_TRAMP) }
        .map(std::mem::forget)
        .map_err(|error| format!("hook failed: {error}"))
}

fn captured_text_system(argument: usize) -> *const c_void {
    if argument == 0 {
        return std::ptr::null();
    }
    let field = CAPTURE_FIELD.load(Ordering::Relaxed);
    let adjust = CAPTURE_ADJUST.load(Ordering::Relaxed);
    text_system_pointer(argument as *const u8, field, adjust)
}

fn text_system_pointer(argument: *const u8, field: usize, adjust: usize) -> *const c_void {
    if argument.is_null() || (adjust != 0 && adjust != 0x10) {
        return std::ptr::null();
    }
    if field == usize::MAX {
        return if adjust == 0 { argument.cast() } else { std::ptr::null() };
    }
    if field >= 0x400 || !field.is_multiple_of(8) {
        return std::ptr::null();
    }
    // SAFETY: the registration wrapper loads this aligned pointer as the `add_fonts` receiver.
    // When `adjust` is 16, the wrapper adds that header before the call, and this does the same.
    let loaded = unsafe { argument.add(field).cast::<*const u8>().read_unaligned() };
    if loaded.is_null() {
        return std::ptr::null();
    }
    loaded.wrapping_add(adjust).cast()
}

#[cfg(all(windows, target_arch = "x86_64"))]
extern "C-unwind" fn font_capture_detour(a0: usize, a1: usize, a2: usize, a3: usize) -> usize {
    let index = CAPTURE_ARGUMENT.load(Ordering::Relaxed);
    let selected = [a0, a1, a2, a3].get(index).copied().unwrap_or(0);
    let text_system = captured_text_system(selected);
    let tramp = CAPTURE_TRAMP.load(Ordering::Acquire);
    // SAFETY: the wrapper's register arguments are forwarded unchanged.
    let original: extern "C-unwind" fn(usize, usize, usize, usize) -> usize = unsafe { std::mem::transmute(tramp) };
    let result = original(a0, a1, a2, a3);
    if !text_system.is_null() {
        TEXT_SYSTEM.store(text_system.cast_mut(), Ordering::Release);
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(flush_pending_fonts));
    }
    result
}

#[cfg(all(not(windows), target_arch = "x86_64"))]
#[allow(clippy::too_many_arguments)]
extern "C-unwind" fn font_capture_detour(a0: usize, a1: usize, a2: usize, a3: usize, a4: usize, a5: usize) -> usize {
    let index = CAPTURE_ARGUMENT.load(Ordering::Relaxed);
    let selected = [a0, a1, a2, a3, a4, a5].get(index).copied().unwrap_or(0);
    let text_system = captured_text_system(selected);
    let tramp = CAPTURE_TRAMP.load(Ordering::Acquire);
    // SAFETY: the wrapper's six SysV register arguments are forwarded unchanged.
    let original: extern "C-unwind" fn(usize, usize, usize, usize, usize, usize) -> usize =
        unsafe { std::mem::transmute(tramp) };
    let result = original(a0, a1, a2, a3, a4, a5);
    if !text_system.is_null() {
        TEXT_SYSTEM.store(text_system.cast_mut(), Ordering::Release);
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(flush_pending_fonts));
    }
    result
}

#[cfg(target_arch = "aarch64")]
extern "C-unwind" fn font_capture_detour() {}

#[cfg(target_arch = "aarch64")]
fn install_enabled(image: &Image) -> String {
    match font_fallback(image).and_then(|slow| locate_font_loader(image, slow)) {
        Ok(target) => {
            match unsafe { Hook::install(target, resolve_font_detour as *const () as usize, &RESOLVE_FONT_TRAMP) } {
                Ok(h) => {
                    std::mem::forget(h);
                    INSTALLED.store(true, Ordering::Release);
                    ensure_font_settings_listener();
                    format!(
                        "FontLoader: hooked TextSystem::resolve_font at {:#x}",
                        target - image.base
                    )
                }
                Err(e) => format!("FontLoader: hook failed: {e}"),
            }
        }
        Err(e) => format!("FontLoader: {e}"),
    }
}

#[cfg(all(windows, target_arch = "x86_64"))]
fn install_font_id(image: &Image, entry: Result<usize, String>) -> String {
    let result = entry.and_then(|entry| {
        // SAFETY: the scalar entry unwraps the same slow call and passed the Win64 forwarding check.
        unsafe { Hook::install(entry, font_id_detour as *const () as usize, &FONT_ID_TRAMP) }.map(|hook| {
            std::mem::forget(hook);
            format!("FontId at {:#x}", entry - image.base)
        })
    });
    result.unwrap_or_else(|error| format!("FontId unavailable: {error}"))
}

#[cfg(target_arch = "x86_64")]
fn install_enabled(image: &Image) -> String {
    let slow = match font_fallback(image) {
        Ok(target) => target,
        Err(error) => return format!("FontLoader: {error}"),
    };
    #[cfg(windows)]
    let scalar = locate_font_id(image, slow);
    match locate_font_loader(image, slow) {
        Ok(target) => match hookable(image, target) {
            Ok(()) => {
                // SAFETY: the candidate validator checks the result and argument registers for this ABI.
                match unsafe { Hook::install(target, resolve_font_detour as *const () as usize, &RESOLVE_FONT_TRAMP) } {
                    Ok(h) => {
                        std::mem::forget(h);
                        INSTALLED.store(true, Ordering::Release);
                        ensure_font_settings_listener();
                        let status = format!(
                            "FontLoader: hooked TextSystem::resolve_font at {:#x}",
                            target - image.base
                        );
                        #[cfg(windows)]
                        let status = format!("{status}, {}", install_font_id(image, scalar));
                        status
                    }
                    Err(error) => format!("FontLoader: hook failed: {error}"),
                }
            }
            Err(refusal) => refusal,
        },
        Err(e) => format!("FontLoader: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_computed_styles_follow_the_current_family_plan() {
        let raw = gpui_inline_shared_str("gg sans").unwrap();
        let plan = FamilyPlan {
            ui: Some("Tilt Neon"),
            code: None,
        };
        let expected = styled_family(raw, &plan).unwrap();
        let start = std::time::Instant::now();
        for _ in 0..100_000 {
            assert_eq!(styled_family(std::hint::black_box(raw), &plan), Some(expected));
        }
        println!("100000 computed styles {:?}", start.elapsed());
        let next = FamilyPlan {
            ui: Some("Other"),
            code: None,
        };
        assert_ne!(styled_family(raw, &next), Some(expected));

        // Non-replaced static families cache `None` while `Arc<str>` (`0x19`) is never cached.
        let mono = static_family("gg sans mono");
        assert_eq!(styled_family(mono, &plan), None);
        assert_eq!(styled_family(mono, &plan), None);
        let mut arc = [0u8; 24];
        arc[0] = 0x19;
        assert_eq!(styled_family(arc, &plan), None);
    }

    #[test]
    fn adjusted_text_system_pointer_skips_the_sixteen_byte_header() {
        let mut header = [0u8; 32];
        let data = header.as_mut_ptr().wrapping_add(16);
        let slot = [header.as_ptr() as usize];
        let found = text_system_pointer(slot.as_ptr().cast(), 0, 0x10);
        assert_eq!(found, data.cast());
        assert!(text_system_pointer(slot.as_ptr().cast(), 0, 3).is_null());
        assert!(text_system_pointer(std::ptr::null(), 0, 0x10).is_null());
        let empty = [0usize];
        assert!(text_system_pointer(empty.as_ptr().cast(), 0, 0x10).is_null());
    }

    #[test]
    fn disabling_font_loader_does_not_run_hook_installation() {
        let called = std::cell::Cell::new(false);
        let status = run_if_enabled(false, "disabled by setting", || {
            called.set(true);
            "hook installed".to_owned()
        });
        assert_eq!(status, "disabled by setting");
        assert!(!called.get());
    }

    #[test]
    fn font_loader_is_enabled_by_default_and_explicit_disable_takes_precedence() {
        use std::ffi::OsStr;

        assert!(font_loader_enabled(None));
        assert!(!font_loader_enabled(Some(OsStr::new("1"))));
        assert!(font_loader_enabled(Some(OsStr::new("true"))));
    }

    #[test]
    fn shared_string_parser_ignores_pointer_backed_variants() {
        let mut inline = [0; 24];
        inline[0] = 7;
        inline[1..8].copy_from_slice(b"gg sans");
        assert_eq!(read_gpui_shared_str(&inline), Some("gg sans"));

        let mut static_string = [0; 24];
        static_string[0] = 24;
        static_string[8..16].copy_from_slice(&1usize.to_le_bytes());
        static_string[16..24].copy_from_slice(&usize::MAX.to_le_bytes());
        assert_eq!(read_gpui_shared_str(&static_string), None);
    }

    #[test]
    fn custom_font_names_use_gpui_inline_storage() {
        let inline = gpui_inline_shared_str("Tilt Neon").unwrap();
        assert_eq!(read_gpui_shared_str(&inline), Some("Tilt Neon"));
        assert!(gpui_inline_shared_str(&"n".repeat(MOST_FONT_FAMILY_BYTES + 1)).is_none());
    }

    #[test]
    fn css_generic_and_stock_families_do_not_start_downloads() {
        for family in ["gg sans", "Monospace", "ui-serif", "emoji", "math"] {
            assert!(is_builtin_font_family(family));
        }
        assert!(!is_builtin_font_family("Tilt Neon"));
    }

    #[test]
    fn cow_and_vec_layout_matches_the_located_phoenix_font_registration() {
        assert_eq!(std::mem::size_of::<Cow<'static, [u8]>>(), NATIVE_FONT_ENTRY_SIZE);
        assert_eq!(std::mem::align_of::<Cow<'static, [u8]>>(), NATIVE_FONT_ENTRY_ALIGN);

        assert_eq!(size_of::<NativeFontList>(), NATIVE_FONT_ENTRY_SIZE);
        assert_eq!(size_of::<NativeBuffer<u8>>(), NATIVE_FONT_ENTRY_SIZE);
        let mut fonts: Vec<Cow<'static, [u8]>> = Vec::with_capacity(2);
        fonts.push(Cow::Owned(vec![1u8, 2, 3]));
        // SAFETY: the owned fixture initializes all three words of both headers.
        let header = unsafe { std::slice::from_raw_parts((&raw const fonts).cast::<usize>(), 3) };
        assert_eq!(header, [fonts.capacity(), fonts.as_ptr() as usize, fonts.len()]);
        // SAFETY: the owned variant holds the three initialized Vec words.
        let entry = unsafe { &*fonts.as_ptr().cast::<NativeBuffer<u8>>() };
        assert_eq!(entry.capacity, 3);
        assert_eq!(entry.data.cast_const(), fonts[0].as_ptr());
        assert_eq!(entry.length, 3);
    }

    #[test]
    fn font_data_is_limited_to_supported_ttf_and_otf_signatures() {
        assert!(is_font_data(b"\0\x01\0\0font"));
        assert!(is_font_data(b"OTTOfont"));
        assert!(!is_font_data(b"<html>"));
        assert!(!is_font_data(b"OT"));
    }

    #[test]
    fn reads_the_family_from_the_downloaded_tilt_neon_fixture() {
        let Some(path) = std::env::var_os("EQUICORD_TEST_TILT_TTF") else {
            return;
        };
        let bytes = read_font_file(std::path::Path::new(&path))
            .unwrap()
            .expect("TrueType face");
        assert_eq!(embedded_family(&bytes).as_deref(), Some("Tilt Neon"));
    }

    #[test]
    fn a_remote_alias_uses_the_embedded_typographic_name_and_refuses_a_truncated_table() {
        let mut bytes = vec![0u8; 12 + 16];
        bytes[4..6].copy_from_slice(&1u16.to_be_bytes());
        bytes[12..16].copy_from_slice(b"name");
        bytes[20..24].copy_from_slice(&28u32.to_be_bytes());
        bytes[24..28].copy_from_slice(&44u32.to_be_bytes());
        for word in [0u16, 2, 30, 3, 1, 0, 1, 6, 0, 3, 1, 0, 16, 8, 6] {
            bytes.extend(word.to_be_bytes());
        }
        bytes.extend("OldFace".encode_utf16().flat_map(u16::to_be_bytes));
        assert_eq!(embedded_family(&bytes).as_deref(), Some("Face"));
        bytes.pop();
        assert_eq!(embedded_family(&bytes), None);
    }

    #[test]
    fn a_single_weight_family_can_use_the_default_face_once() {
        let attempts = std::cell::Cell::new(0);
        let faces = google_faces("Tilt+Neon", |url| {
            assert!(google_font_url(url));
            attempts.set(attempts.get() + 1);
            if url.contains(":wght") {
                return None;
            }
            assert_eq!(url, "https://fonts.googleapis.com/css2?family=Tilt+Neon&display=swap");
            Some(b"url(https://fonts.gstatic.com/s/a.ttf) url(https://fonts.gstatic.com/s/a.ttf)".to_vec())
        });
        assert_eq!(attempts.get(), 2);
        assert_eq!(faces, ["https://fonts.gstatic.com/s/a.ttf"]);
    }

    #[test]
    fn google_font_css_keeps_ttf_and_otf_and_drops_woff2() {
        let css = "@font-face{src:url(https://fonts.gstatic.com/s/tilt/v1/a.woff2) format('woff2'),url(https://fonts.gstatic.com/s/tilt/v1/a.ttf) format('truetype')}";
        assert_eq!(google_face_urls(css), ["https://fonts.gstatic.com/s/tilt/v1/a.ttf"]);
        assert!(google_face_urls("url(https://fonts.gstatic.com/s/a.woff2)").is_empty());
        assert!(google_face_urls("url(https://evil.example/a.ttf)").is_empty());
        assert!(google_font_url(
            "https://fonts.googleapis.com/css2?family=Tilt+Neon&display=swap"
        ));
        assert!(!google_font_url("https://fonts.gstatic.com/s/a.ttf\" -o evil"));
    }

    #[test]
    fn theme_font_sync_does_not_require_the_resolve_hook() {
        use std::ffi::OsStr;
        assert!(font_loader_enabled(None));
        assert!(theme_font_sync_enabled(None));
        assert!(!theme_font_sync_enabled(Some(OsStr::new("1"))));
    }

    #[test]
    fn ui_family_replaces_ui_and_display_fonts_and_preserves_icons_emoji_and_code() {
        let plan = FamilyPlan {
            ui: Some("Tilt Neon"),
            code: None,
        };
        for ui in [
            "gg sans",
            ".SystemUIFont",
            ".SystemFont",
            "system-ui",
            "ui-sans-serif",
            "sans-serif",
            "ABC Ginto Nord",
            "ABC Ginto Discord Nord",
            "Segoe UI",
            "",
        ] {
            assert_eq!(replacement(ui, &plan), Some("Tilt Neon"), "{ui}");
        }
        for preserved in [
            "gg sans mono",
            "gg mono",
            "monospace",
            "Lilex",
            "Consolas",
            "Segoe UI Emoji",
            "Apple Color Emoji",
            "Noto Color Emoji",
            "Twemoji",
            "Segoe Fluent Icons",
            "lucide",
            "codicon",
            "Tilt Neon",
            "OtherCustom",
        ] {
            assert_eq!(replacement(preserved, &plan), None, "{preserved}");
        }
        let with_code = FamilyPlan {
            ui: Some("Tilt Neon"),
            code: Some("JetBrains Mono"),
        };
        assert_eq!(replacement("monospace", &with_code), Some("JetBrains Mono"));
        assert_eq!(replacement("Lilex", &with_code), Some("JetBrains Mono"));
        assert_eq!(replacement("Segoe UI Emoji", &with_code), None);
        let cleared = FamilyPlan { ui: None, code: None };
        assert_eq!(replacement("Tilt Neon", &cleared), None);
        assert_eq!(replacement("JetBrains Mono", &cleared), None);
        assert_eq!(replacement("gg sans", &cleared), None);
    }

    #[test]
    fn unmarked_custom_families_do_not_belong_to_a_previous_theme() {
        let plan = FamilyPlan {
            ui: Some("Tilt Neon"),
            code: Some("Lilex"),
        };
        assert_eq!(replacement("other ui", &plan), None);
        assert_eq!(replacement("Other Mono", &plan), None);
        assert_eq!(replacement("Other UI", &plan), None);
        assert_eq!(replacement("Unrelated", &plan), None);
    }

    #[test]
    fn computed_styles_keep_their_original_ui_and_code_faces_across_skipped_themes() {
        let shared = FamilyPlan {
            ui: Some("Tilt Neon"),
            code: Some("Tilt Neon"),
        };
        let changed = FamilyPlan {
            ui: Some("Inter"),
            code: Some("Lilex"),
        };
        let cleared = FamilyPlan { ui: None, code: None };
        for (face, expected) in [("ABC Ginto Discord", "Inter"), ("Consolas", "Lilex")] {
            let original = gpui_inline_shared_str(face).unwrap();
            let cached = styled_family(original, &shared).unwrap();
            assert_eq!(readable_family(&cached), Some("Tilt Neon"));
            assert_eq!(styled_family(original, &shared), Some(cached));
            let updated = styled_family(cached, &changed).unwrap();
            assert_eq!(readable_family(&updated), Some(expected));
            assert_eq!(styled_family(cached, &cleared), Some(original));
            assert_eq!(styled_family(updated, &cleared), Some(original));
        }
        assert_eq!(styled_family([0x19; 24], &shared), None);
        assert_eq!(
            styled_family(gpui_inline_shared_str("Tilt Neon").unwrap(), &cleared),
            None
        );
    }

    #[test]
    fn arc_families_are_read_in_detour_only_and_static_names_work() {
        let mut arc = [0u8; 24];
        arc[0] = 0x19;
        arc[8..16].copy_from_slice(&1usize.to_le_bytes());
        arc[16..24].copy_from_slice(&7usize.to_le_bytes());
        assert!(readable_family(&arc).is_none());

        #[repr(C)]
        struct FakeArcInner {
            _counts: [usize; 2],
            bytes: [u8; 13],
        }
        let arc_inner = FakeArcInner {
            _counts: [1, 1],
            bytes: *b".SystemUIFont",
        };
        let mut arc_live = [0u8; 24];
        arc_live[0] = 0x19;
        arc_live[8..16].copy_from_slice(&((&raw const arc_inner) as usize).to_le_bytes());
        arc_live[16..24].copy_from_slice(&13usize.to_le_bytes());
        assert!(readable_family(&arc_live).is_none());
        assert_eq!(readable_family_in_detour(&arc_live), Some(".SystemUIFont"));
        let plan = FamilyPlan {
            ui: Some("Tilt Neon"),
            code: None,
        };
        let font = NativeFont {
            family: arc_live,
            attributes: [std::mem::MaybeUninit::uninit(); 24],
        };
        extern "C-unwind" fn resolve(_: *const c_void, font: *const NativeFont) -> FontResult {
            // SAFETY: the fixture supplies the live borrowed font or a scratch copy.
            let name = readable_family_in_detour(unsafe { &(*font).family }).unwrap();
            FontResult {
                tag: 1,
                id: std::mem::MaybeUninit::new(if name == "Tilt Neon" { 42 } else { 7 }),
            }
        }
        // SAFETY: the fake Arc and its counts stay live throughout both callbacks.
        let result = unsafe { themed_font(resolve, std::ptr::null(), &font, &plan) };
        assert_eq!(result.and_then(FontResult::font_id), Some(42));
        assert_eq!(arc_inner._counts, [1, 1]);
        assert_eq!(font.family, arc_live);

        let text = "gg sans";
        let mut raw = [0u8; 24];
        raw[0] = 0x18;
        raw[8..16].copy_from_slice(&(text.as_ptr() as usize).to_le_bytes());
        raw[16..24].copy_from_slice(&text.len().to_le_bytes());
        assert_eq!(readable_family(&raw), Some("gg sans"));
        let inline = gpui_inline_shared_str("Tilt Neon").unwrap();
        assert_eq!(read_gpui_shared_str(&inline), Some("Tilt Neon"));

        let long_name = "Fira Sans Extra Condensed";
        let static_raw = gpui_shared_str(long_name).unwrap();
        assert_eq!(static_raw[0], 0x18);
        assert_eq!(readable_family(&static_raw), Some(long_name));
    }

    #[test]
    fn failed_fonts_are_skipped_in_ordered_fallback_stacks() {
        let stack = vec![
            "BrokenMissingFont".to_owned(),
            "Tilt Neon".to_owned(),
            "sans-serif".to_owned(),
        ];
        mark_font_failed("BrokenMissingFont", true);
        assert_eq!(select_from_stack(&stack), Some("Tilt Neon"));
        mark_font_failed("BrokenMissingFont", false);
        assert_eq!(select_from_stack(&stack), Some("BrokenMissingFont"));
    }

    #[test]
    fn resolver_arguments_follow_the_host_x64_abi() {
        assert_eq!(
            resolve_font_arguments(Abi::Win64),
            Ok([Register::RCX, Register::RDX, Register::R8].as_slice())
        );
        assert_eq!(
            resolve_font_arguments(Abi::SysV),
            Ok([Register::RDI, Register::RSI].as_slice())
        );
        assert!(resolve_font_arguments(Abi::Arm64).is_err());
    }

    #[test]
    fn sysv_calls_invalidate_rdi_and_rsi_argument_values() {
        let code = [
            0xE8, 0, 0, 0, 0, // call
            0x48, 0x89, 0xF8, // mov rax, rdi
            0xE8, 0, 0, 0, 0, // call
        ];
        let instructions: Vec<_> = Decoder::with_ip(64, &code, 0x1000, DecoderOptions::NONE)
            .into_iter()
            .collect();
        assert!(!register_forwards_argument(
            &instructions,
            2,
            Register::RDI,
            Register::RDI,
            Abi::SysV,
            0
        ));
        assert!(!register_forwards_argument(
            &instructions,
            2,
            Register::RSI,
            Register::RSI,
            Abi::SysV,
            0
        ));
        assert!(register_forwards_argument(
            &instructions,
            2,
            Register::RDI,
            Register::RDI,
            Abi::Win64,
            0
        ));
    }

    #[test]
    fn changing_the_font_reuses_one_cell_per_family_up_to_the_cap() {
        // Exhaust an isolated pool so the resolver tests can use the real theme stacks.
        let slot = AtomicPtr::new(std::ptr::null_mut());
        let names = Interner::new(
            "test families",
            MOST_FONT_FAMILIES,
            MOST_FONT_FAMILIES * MAX_FONT_FAMILY_BYTES,
        );
        let cells = Mutex::new(Vec::new());
        let publish = |name: &str| publish_in(&slot, name, &names, &cells);
        assert_eq!(publish("nobody sans"), Ok(()));
        let first = slot.load(Ordering::Acquire);
        let started = std::time::Instant::now();
        for _ in 0..10_000 {
            publish("nobody sans").unwrap();
        }
        eprintln!("10,000 cached family publications: {:?}", started.elapsed());
        assert_eq!(slot.load(Ordering::Acquire), first);
        for index in 0..1000 {
            let _ = publish(&format!("nobody sans {index}"));
        }
        assert_eq!(publish("nobody sans"), Ok(()));
        assert_eq!(slot.load(Ordering::Acquire), first);
        assert_eq!(publish("nobody serif"), Err(FamilyRefused::Full(PoolFull)));
        assert_eq!(cells.lock().unwrap().len(), MOST_FONT_FAMILIES);
    }

    #[test]
    fn a_family_name_exceeding_the_cap_is_refused() {
        let name = "n".repeat(MAX_FONT_FAMILY_BYTES + 1);
        assert_eq!(
            publish_font_family(&FONT_LOADER_FAMILY, &name),
            Err(FamilyRefused::TooLong)
        );
    }

    #[test]
    fn locates_the_x86_sites() {
        use crate::utils::pins::{Address, Pins};
        for variable in ["EQUICORD_TEST_PE", "EQUICORD_TEST_ELF", "EQUICORD_TEST_MACHO"] {
            let Some((_memory, image)) = crate::utils::image::testing::load(variable) else {
                continue;
            };
            if image.arm64 {
                continue;
            }
            let at = |address: usize| Address(address - image.base);
            let mut pins = Pins::open(&image, "font_loader");
            let args = resolve_font_arguments(crate::utils::arguments::abi(&image).unwrap()).unwrap();
            let resolve_font = font_fallback(&image)
                .and_then(|slow| locate_font_loader(&image, slow))
                .and_then(|target| super::super::locate::x86_entry(&image, target, args.len()));
            if variable == "EQUICORD_TEST_PE" {
                assert!(resolve_font.is_ok(), "{resolve_font:?}");
                let slow = font_fallback(&image).unwrap();
                let scalar = locate_font_id(&image, slow).expect("Win64 FontId");
                assert_ne!(scalar, resolve_font.as_ref().copied().unwrap());
                let (_, end) = image.function_bounds(scalar).unwrap();
                let mut code = super::super::locate::x86_code(&image, scalar, end);
                let at = (0..code.len()).find(|&at| scalar_font_call(&code, at, slow)).unwrap();
                code[at + 3].set_op0_register(Register::RCX);
                assert!(!scalar_font_call(&code, at, slow), "FontId must return through RAX");
                let registration = locate_font_registration(&image).unwrap();
                text_system_source(&image, &registration).expect("TextSystem receiver");
                pins.address("font_id", scalar);
            }
            pins.pin("resolve_font", resolve_font.ok().map(at));
            let fonts = locate_font_registration(&image).ok();
            pins.pin("add_fonts", fonts.map(|t| at(t.add_fonts)));
            pins.pin("alloc", fonts.map(|t| at(t.alloc)));
        }
    }

    #[test]
    fn refuses_arm64_until_argument_forwarding_is_validated() {
        let Some((_mem, image)) = crate::utils::image::testing::load("EQUICORD_TEST_MACHO") else {
            return;
        };
        if image.arm64 {
            assert_eq!(
                font_fallback(&image).unwrap_err(),
                "ARM64 argument forwarding validation is not available"
            );
        }
    }

    #[test]
    #[ignore]
    fn diagnose_theme_font_capture() {
        let Some((_memory, image)) = crate::utils::image::testing::load("EQUICORD_TEST_PE") else {
            println!("EQUICORD_TEST_PE not set, skipping");
            return;
        };
        let found = locate_font_registration(&image).expect("font registration");
        let source = text_system_source(&image, &found).expect("TextSystem receiver");
        println!(
            "add_fonts {:#x} alloc {:#x} wrapper {:#x} source {source:?}",
            found.add_fonts - image.base,
            found.alloc - image.base,
            found.wrapper - image.base
        );
        crate::utils::arguments::forwards(&image, found.wrapper, 2)
            .unwrap_or_else(|error| panic!("{}", error.describe("font registration wrapper")));
    }

    #[test]
    #[ignore]
    fn diagnose_resolve_font_candidates() {
        use crate::patches::locate;
        use crate::utils::image::testing::load;
        use iced_x86::{Decoder, DecoderOptions, Instruction, Mnemonic};
        let Some((_memory, image)) = load("EQUICORD_TEST_PE") else {
            println!("EQUICORD_TEST_PE not set, skipping");
            return;
        };
        if image.arm64 {
            println!("Not x86_64, skipping");
            return;
        }

        let ts_fns = locate::functions_referencing(&image, b"gpui::text_system");
        println!(
            "gpui::text_system functions: {:?}",
            ts_fns.iter().map(|&f| f - image.base).collect::<Vec<_>>()
        );

        if ts_fns.is_empty() {
            println!("gpui::text_system not found");
            return;
        }

        let slow = ts_fns
            .iter()
            .filter_map(|&f| image.function_bounds(f).map(|(s, e)| (e - s, f)))
            .min_by_key(|&(size, _)| size)
            .map(|(_, f)| f)
            .expect("gpui::text_system missing bounds");
        println!("Slow function (smallest): {:#x} (rva {:#x})", slow, slow - image.base);

        let bounds = image.function_bounds(slow).expect("slow function bounds");
        let code = image.read(bounds.0, bounds.1 - bounds.0).expect("slow function code");
        let instructions: Vec<Instruction> = Decoder::with_ip(64, code, bounds.0 as u64, DecoderOptions::NONE)
            .into_iter()
            .collect();
        println!(
            "Slow function size: {} bytes, {} instructions",
            bounds.1 - bounds.0,
            instructions.len()
        );

        let callers: Vec<usize> = image
            .call_refs(slow)
            .into_iter()
            .filter_map(|site| image.function_start(site))
            .collect();
        let mut callers = callers;
        callers.sort_unstable();
        callers.dedup();
        println!("\nCallers of slow function ({}):", callers.len());
        for &caller in &callers {
            let caller_bounds = image.function_bounds(caller);
            println!(
                "  Caller: {:#x} (rva {:#x}), bounds: {:?}",
                caller,
                caller - image.base,
                caller_bounds.map(|(s, e)| (s - image.base, e - image.base))
            );
        }

        for &candidate in &callers {
            let Some((start, end)) = image.function_bounds(candidate) else {
                println!("  Candidate {:#x}: no bounds", candidate);
                continue;
            };
            let size = end - start;
            let code = image.read(start, size).expect("candidate code");
            let instructions: Vec<Instruction> = Decoder::with_ip(64, code, start as u64, DecoderOptions::NONE)
                .into_iter()
                .collect();

            println!(
                "\n=== Candidate {:#x} (rva {:#x}), size: {} bytes, {} instructions ===",
                candidate,
                candidate - image.base,
                size,
                instructions.len()
            );
            for ins in &instructions {
                println!("  {:#x}: {:?}", ins.ip(), ins);
            }

            let direct_calls: Vec<_> = instructions
                .iter()
                .filter(|ins| ins.op0_kind() == iced_x86::OpKind::NearBranch64 && ins.mnemonic() == Mnemonic::Call)
                .map(|ins| (ins.ip() as usize, ins.near_branch_target() as usize))
                .collect();
            if !direct_calls.is_empty() {
                println!("  Direct calls:");
                for (site, target) in direct_calls {
                    println!(
                        "    {:#x} -> {:#x} (rva {:#x})",
                        site,
                        target,
                        target.saturating_sub(image.base)
                    );
                }
            }

            let hookable_result = super::hookable(&image, candidate);
            println!("  hookable: {:?}", hookable_result);

            let args = resolve_font_arguments(crate::utils::arguments::abi(&image).unwrap()).unwrap();
            let args_check = crate::utils::arguments::forwards(&image, candidate, args.len());
            println!("  forwards({args:?}): {args_check:?}");
        }

        let intermediate = slow;
        if image.function_bounds(intermediate).is_some() {
            println!(
                "\n=== Intermediate function at {:#x} (rva {:#x}) ===",
                intermediate,
                intermediate - image.base
            );
            let (start, end) = image.function_bounds(intermediate).unwrap();
            let size = end - start;
            let code = image.read(start, size).expect("intermediate code");
            let instructions: Vec<Instruction> = Decoder::with_ip(64, code, start as u64, DecoderOptions::NONE)
                .into_iter()
                .collect();
            println!("  Size: {} bytes, {} instructions", size, instructions.len());
            for ins in &instructions {
                println!("  {:#x}: {:?}", ins.ip(), ins);
            }

            let direct_calls: Vec<_> = instructions
                .iter()
                .filter(|ins| ins.op0_kind() == iced_x86::OpKind::NearBranch64 && ins.mnemonic() == Mnemonic::Call)
                .map(|ins| (ins.ip() as usize, ins.near_branch_target() as usize))
                .collect();
            if !direct_calls.is_empty() {
                println!("  Direct calls:");
                for (site, target) in direct_calls {
                    println!(
                        "    {:#x} -> {:#x} (rva {:#x})",
                        site,
                        target,
                        target.saturating_sub(image.base)
                    );
                }
            }
        } else {
            println!("\nIntermediate function at {:#x} not found", intermediate);
        }

        // Check which candidates call the intermediate function
        println!("\n=== Checking calls to intermediate function ===");
        let intermediate_callees = image.callees(intermediate, crate::utils::image::Callees::CALLS);
        println!(
            "Functions calling intermediate: {:?}",
            intermediate_callees.iter().map(|&c| c - image.base).collect::<Vec<_>>()
        );
    }

    #[test]
    #[cfg(all(windows, target_arch = "x86_64"))]
    fn windows_font_id_and_pair_detours_resolve_the_same_run_without_taking_ownership() {
        let _home = settings_model::tests::Home::new("font-id");
        extern "C-unwind" fn lookup(_: *const c_void, font: *const NativeFont) -> FontResult {
            // SAFETY: the fixture initializes every attribute byte and lends the font to this call.
            let font = unsafe { &*font };
            // SAFETY: the fixture initialized the complete tail.
            assert!(font.attributes.iter().all(|b| unsafe { b.assume_init() } == 77));
            let name = readable_family_in_detour(&font.family).unwrap();
            if name == "Absent" {
                return FontResult {
                    tag: 0,
                    id: std::mem::MaybeUninit::uninit(),
                };
            }
            let id = match name {
                "Another Face" => 101,
                "Tilt Neon" => 102,
                _ => 7,
            };
            FontResult {
                tag: 1,
                id: std::mem::MaybeUninit::new(id),
            }
        }
        extern "C-unwind" fn stock(_: *const c_void, _: *const NativeFont) -> usize {
            9
        }
        RESOLVE_FONT_TRAMP.store(lookup as *const () as usize, Ordering::Release);
        FONT_ID_TRAMP.store(stock as *const () as usize, Ordering::Release);
        let system = std::ptr::dangling::<u8>().cast();
        let attributes = [std::mem::MaybeUninit::new(77); 24];
        let css = r#"
            @import url('https://fonts.googleapis.com/css2?family=Tilt+Neon&display=swap');
            :root {
                --font-primary: 'Tilt Neon', system-ui, sans-serif;
                --font-display: 'Tilt Neon', system-ui, sans-serif;
                --font-headline: 'Tilt Neon', system-ui, sans-serif;
            }
            *:not(code):not(code *):not(pre):not(pre *):not(kbd):not(samp) {
                font-family: 'Tilt Neon', system-ui, sans-serif !important;
            }
        "#;
        // The fake resolver already has this family. Never start a download in the test.
        reserve_family("Tilt Neon");
        sync_palette(styles::palette_from_css(css, false));
        assert_eq!(current_plan().ui, Some("Tilt Neon"));
        let mut style = [0xa5; 256];
        style[96..120].copy_from_slice(&gpui_inline_shared_str("gg sans").unwrap());
        let original = style;
        apply_computed_font(style.as_mut_ptr(), 96);
        assert_ne!(style[96..120], original[96..120]);
        assert_eq!(style[..96], original[..96]);
        assert_eq!(style[120..], original[120..]);
        let mut runs = [
            gpui_inline_shared_str("gg sans").unwrap(),
            static_family("ABC Ginto Discord Nord"),
            static_family(".SystemUIFont"),
        ]
        .map(|family| (family, NativeFont { family, attributes }));
        for (_, font) in &mut runs {
            // Direct text constructors can skip Style resolution entirely.
            assert_eq!(font_id_detour(system, font), 102);
            assert_eq!(resolve_font_detour(system, font).font_id(), Some(102));
            apply_computed_font(font.family.as_mut_ptr(), 0);
            assert_eq!(readable_family(&font.family), Some("Tilt Neon"));
            assert_eq!(font_id_detour(system, font), 102);
        }
        sync_palette(styles::ThemePalette::default());
        for (original, mut font) in runs {
            assert_eq!(font_id_detour(system, &font), 7);
            apply_computed_font(font.family.as_mut_ptr(), 0);
            assert_eq!(font.family, original);
        }
        for (face, target, expected) in [
            (gpui_inline_shared_str("gg sans").unwrap(), "Tilt Neon", 102),
            (static_family("ABC Ginto Discord Nord"), "Another Face", 101),
            (static_family(".SystemUIFont"), "Tilt Neon", 102),
        ] {
            let mut font = NativeFont {
                family: face,
                attributes,
            };
            let stack = ["Absent".to_owned(), "Missing".to_owned(), target.to_owned()];
            // SAFETY: this fixture holds a live, non-owning family in the native slot.
            unsafe { apply_css_family(font.family.as_mut_ptr(), &stack) };
            let cached = font.family;
            assert_eq!(font_id_detour(system, &font), expected);
            assert_eq!(resolve_font_detour(system, &font).font_id(), Some(expected));
            assert_eq!(font.family, cached);
            assert_eq!(original_family(cached), face);
        }
        for family in [
            "gg sans mono",
            "Segoe UI Emoji",
            "Segoe Fluent Icons",
            "Noto Sans Arabic",
        ] {
            let font = NativeFont {
                family: static_family(family),
                attributes,
            };
            assert_eq!(font_id_detour(system, &font), 9);
            assert_eq!(resolve_font_detour(system, &font).font_id(), Some(7));
        }
        RESOLVE_FONT_TRAMP.store(0, Ordering::Release);
        FONT_ID_TRAMP.store(0, Ordering::Release);
    }

    #[test]
    fn resolving_fallbacks_preserves_the_original_arc_and_returns_both_words() {
        extern "C-unwind" fn resolve(system: *const c_void, font: *const NativeFont) -> FontResult {
            // SAFETY: the test supplies an initialized font and a borrowed counter.
            let (font, calls) = unsafe { (&*font, &*system.cast::<std::cell::Cell<usize>>()) };
            calls.set(calls.get() + 1);
            // SAFETY: the test initializes the entire tail.
            assert_eq!(unsafe { font.attributes[23].assume_init() }, 77);
            let name = readable_family(&font.family).unwrap();
            FontResult {
                tag: 1,
                id: std::mem::MaybeUninit::new(if name == "Tilt Neon" { 42 } else { 7 }),
            }
        }
        let mut family = [0; 24];
        family[0] = 0x19;
        family[8..16].copy_from_slice(&0x1234usize.to_le_bytes());
        family[16..24].copy_from_slice(&13usize.to_le_bytes());
        let font = NativeFont {
            family,
            attributes: [std::mem::MaybeUninit::new(77); 24],
        };
        let calls = std::cell::Cell::new(0usize);
        let system = (&raw const calls).cast();
        // SAFETY: the test callback borrows these local values only during resolution.
        let result = unsafe { resolve_candidates(resolve, system, &font, &["Missing", "Tilt Neon", "gg sans"]) };
        assert_eq!(result.and_then(FontResult::font_id), Some(42));
        assert_eq!(calls.get(), 3);
        assert_eq!(font.family, family);
        assert_eq!(size_of::<FontResult>(), 16);
        assert_eq!(size_of::<NativeFont>(), 48);
    }
}
