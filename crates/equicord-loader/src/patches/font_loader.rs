use std::borrow::Cow;
use std::collections::{BTreeSet, HashSet};
use std::ffi::c_void;
use std::io::Read;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicUsize, Ordering};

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
const MOST_FONT_FILES: usize = 6;
const MAX_FONT_FILE_BYTES: usize = 8 << 20;
const MAX_PENDING_FONT_BYTES: usize = 16 << 20;
const MAX_FONT_CSS_BYTES: usize = 512 << 10;
const NATIVE_FONT_ENTRY_SIZE: usize = 0x18;
const NATIVE_FONT_ENTRY_ALIGN: usize = 8;

static RESOLVE_FONT_TRAMP: AtomicUsize = AtomicUsize::new(0);
static INSTALLED: AtomicBool = AtomicBool::new(false);
static INSTALLING: AtomicBool = AtomicBool::new(false);
static FONT_LOADER_FAMILY: AtomicPtr<&'static str> = AtomicPtr::new(std::ptr::null_mut());
static FONT_LOADER_CODE_FAMILY: AtomicPtr<&'static str> = AtomicPtr::new(std::ptr::null_mut());
static FAMILY_NAMES: Interner = Interner::new(
    "font families",
    MOST_FONT_FAMILIES,
    MOST_FONT_FAMILIES * MOST_FONT_FAMILY_BYTES,
);
static FONT_FAMILIES: Mutex<Vec<&'static &'static str>> = Mutex::new(Vec::new());
static FONT_REGISTERED: Mutex<Option<HashSet<String>>> = Mutex::new(None);
static FONT_ADD_FONTS: AtomicUsize = AtomicUsize::new(0);
static FONT_ALLOC: AtomicUsize = AtomicUsize::new(0);
static FONT_PENDING: Mutex<Vec<Vec<u8>>> = Mutex::new(Vec::new());
static FONT_PENDING_READY: AtomicBool = AtomicBool::new(false);
static TEXT_SYSTEM: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());

type NativeFontList = Vec<Cow<'static, [u8]>>;

#[cfg_attr(target_arch = "aarch64", allow(dead_code))]
fn hookable(image: &Image, target: usize) -> Result<(), String> {
    if image.arm64 {
        return Ok(());
    }
    crate::utils::arguments::forwards(image, target, 2).map_err(|refusal| refusal.describe("FontLoader: hook target"))
}

fn resolve_font_arguments(abi: Abi) -> Result<[Register; 2], String> {
    match abi {
        Abi::Win64 => Ok([Register::RCX, Register::RDX]),
        Abi::SysV => Ok([Register::RDI, Register::RSI]),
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
            && register_forwards_argument(&instructions, at, arguments[0], arguments[0], abi, 0)
            && register_forwards_argument(&instructions, at, arguments[1], arguments[1], abi, 0)
    });
    if !forwards_text_system_and_font {
        return Err(format!(
            "does not call gpui::text_system with its original {:?}/{:?} arguments",
            arguments[0], arguments[1]
        ));
    }

    Ok(())
}

pub fn locate_font_loader(image: &Image) -> Result<usize, String> {
    if image.arm64 {
        return Err("ARM64 argument forwarding validation is not available".to_owned());
    }
    let ts_fns = functions_referencing(image, b"gpui::text_system");

    if ts_fns.is_empty() {
        return Err("gpui::text_system not found".to_owned());
    }

    let slow = ts_fns
        .iter()
        .filter_map(|&f| image.function_bounds(f).map(|(s, e)| (e - s, f)))
        .min_by_key(|&(size, _)| size)
        .map(|(_, f)| f)
        .ok_or_else(|| "gpui::text_system missing bounds".to_owned())?;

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
#[derive(Debug, Clone, Copy)]
#[cfg_attr(target_arch = "aarch64", allow(dead_code))]
pub struct FontRegistration {
    pub add_fonts: usize,
    pub alloc: usize,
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
    Ok(FontRegistration { add_fonts, alloc })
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
    if family.len() > MOST_FONT_FAMILY_BYTES {
        crate::log(&format!(
            "font_loader: the family name is {} bytes, longer than the {MOST_FONT_FAMILY_BYTES} kept, pick a shorter one",
            family.len()
        ));
        return Err(FamilyRefused::TooLong);
    }
    let name = FAMILY_NAMES.get(family).map_err(FamilyRefused::Full)?;
    let mut families = FONT_FAMILIES.lock().unwrap_or_else(|e| e.into_inner());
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

fn ensure_google_font_registered(family: String) {
    {
        let mut guard = FONT_REGISTERED.lock().unwrap_or_else(|e| e.into_inner());
        let set = guard.get_or_insert_with(HashSet::new);
        if !set.insert(family.clone()) {
            return;
        }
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
                    let css_url =
                        format!("https://fonts.googleapis.com/css2?family={encoded}:wght@400;500;600;700&display=swap");
                    #[cfg(target_os = "macos")]
                    let css = {
                        // Classic Safari UA instructs Google Fonts CSS2 to serve direct .ttf URLs.
                        let Ok(out) = std::process::Command::new("/usr/bin/curl")
                            .args([
                                "-sL",
                                "--max-time",
                                "8",
                                "-A",
                                "Mozilla/5.0 (Macintosh; U; Intel Mac OS X 10_6_8; en-us) AppleWebKit/533.21.1",
                                &css_url,
                            ])
                            .output()
                        else {
                            return false;
                        };
                        if !out.status.success() {
                            return false;
                        }
                        out.stdout
                    };
                    // Phoenix's HTTP client refuses requests until Discord is ready.
                    #[cfg(not(target_os = "macos"))]
                    let Some(css) = (0..20).find_map(|attempt| {
                        if attempt > 0 {
                            std::thread::sleep(std::time::Duration::from_secs(3));
                        }
                        crate::api::rest::download_https(&css_url)
                    }) else {
                        crate::log(&format!("FontLoader: no CSS response for {family}"));
                        return false;
                    };
                    if css.len() > MAX_FONT_CSS_BYTES {
                        crate::log(&format!(
                            "FontLoader: CSS for {family} exceeds the {MAX_FONT_CSS_BYTES}-byte limit"
                        ));
                        return false;
                    }
                    let css = String::from_utf8_lossy(&css);
                    let mut idx = 0usize;
                    for part in css.split("url(").skip(1) {
                        let Some(end) = part.find(')') else { continue };
                        let url = part[..end].trim().trim_matches(|c| c == '\'' || c == '"');
                        if !url.starts_with("https://fonts.gstatic.com/")
                            || (!url.ends_with(".ttf") && !url.ends_with(".otf"))
                        {
                            continue;
                        }
                        let ext = if url.ends_with(".otf") { "otf" } else { "ttf" };
                        let dest = dir.join(format!("face-{idx}.{ext}"));
                        idx += 1;
                        #[cfg(target_os = "macos")]
                        let bytes = std::process::Command::new("/usr/bin/curl")
                            .args(["-sL", "--max-time", "10", url])
                            .output()
                            .ok()
                            .filter(|out| out.status.success())
                            .map(|out| out.stdout);
                        #[cfg(not(target_os = "macos"))]
                        let bytes = crate::api::rest::download_https(url);
                        if let Some(bytes) =
                            bytes.filter(|bytes| bytes.len() <= MAX_FONT_FILE_BYTES && is_font_data(bytes))
                        {
                            if std::fs::write(&dest, bytes).is_ok() {
                                ttf_files.push(dest);
                            }
                        } else {
                            crate::log(&format!("FontLoader: rejected invalid or oversized font from {url}"));
                        }
                        if idx >= MOST_FONT_FILES {
                            break;
                        }
                    }
                }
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
                    queued
                }
            })();
            if !registered {
                crate::log(&format!(
                    "FontLoader: no usable font faces were registered for {family}"
                ));
                if let Some(registered) = FONT_REGISTERED.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
                    registered.remove(&family);
                }
            }
        });
    if let Err(error) = spawned {
        if let Some(registered) = FONT_REGISTERED.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            registered.remove(&retry_family);
        }
        crate::log(&format!("FontLoader: could not start font download: {error}"));
    }
}

// The FontLoader plugin is the user's own choice, so it wins over a theme's fonts.
fn sync_font_loader_state() {
    let theme = styles::active_palette_for_mode(styles::host_light_mode());
    let plugin = settings_model::get_or("plugins.FontLoader.enabled", false)
        .then(|| settings_model::value("plugins.FontLoader.selectedFont"))
        .flatten()
        .and_then(|v| v.as_str().map(str::trim).map(str::to_owned))
        .filter(|family| !family.is_empty());
    let on_code = settings_model::get_or("plugins.FontLoader.applyOnCodeBlocks", false);
    let code = plugin.clone().filter(|_| on_code).or(theme.font_code);
    let slots = [&FONT_LOADER_FAMILY, &FONT_LOADER_CODE_FAMILY];
    let before = slots.map(|slot| slot.load(Ordering::Acquire));
    for (slot, family) in [
        (&FONT_LOADER_FAMILY, plugin.or(theme.font_ui)),
        (&FONT_LOADER_CODE_FAMILY, code),
    ] {
        match family {
            Some(family) if publish_font_family(slot, &family).is_ok() => ensure_google_font_registered(family),
            _ => slot.store(std::ptr::null_mut(), Ordering::Release),
        }
    }
    let (text_system, add_fonts) = (
        TEXT_SYSTEM.load(Ordering::Acquire),
        FONT_ADD_FONTS.load(Ordering::Acquire),
    );
    if before == slots.map(|slot| slot.load(Ordering::Acquire)) || text_system.is_null() || add_fonts == 0 {
        return;
    }
    // Windows keep the font ids they resolved until add_fonts bumps the text system's generation.
    // SAFETY: `add_fonts` is `TextSystem::add_fonts(&self, Vec<Cow<'static, [u8]>>)`, which takes its locks
    // itself, and an empty Vec owns no buffer. `text_system` is the `&TextSystem` resolve_font was called with,
    // which lives as long as the app.
    unsafe {
        let add_fonts: extern "C-unwind" fn(*const c_void, *mut NativeFontList) -> *mut c_void =
            std::mem::transmute(add_fonts);
        let mut empty = NativeFontList::new();
        if !add_fonts(text_system, &mut empty).is_null() {
            crate::log("FontLoader: TextSystem::add_fonts rejected the empty generation update");
        }
    }
}

pub fn theme_changed() {
    if INSTALLED.load(Ordering::Acquire) {
        sync_font_loader_state();
    }
}

pub fn start() {
    if INSTALLED.load(Ordering::Acquire) {
        sync_font_loader_state();
    }
}

fn on_font_loader_setting_change(path: &str) {
    if path.starts_with("plugins.FontLoader.") {
        sync_font_loader_state();
    }
}

fn read_gpui_shared_str(raw: &[u8; 24]) -> Option<&str> {
    let tag = raw[0];
    let len = usize::from(tag);
    (len <= 23).then(|| std::str::from_utf8(&raw[1..1 + len]).ok())?
}

fn gpui_inline_shared_str(family: &str) -> Option<[u8; 24]> {
    let family = family.as_bytes();
    if family.len() > MOST_FONT_FAMILY_BYTES {
        return None;
    }
    let mut raw = [0; 24];
    raw[0] = family.len() as u8;
    raw[1..1 + family.len()].copy_from_slice(family);
    Some(raw)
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

fn install_pending_fonts(text_system: *const c_void) {
    let add_fonts = FONT_ADD_FONTS.load(Ordering::Acquire);
    let alloc = FONT_ALLOC.load(Ordering::Acquire);
    if add_fonts == 0 || alloc == 0 || !FONT_PENDING_READY.swap(false, Ordering::AcqRel) {
        return;
    }
    let mut fonts = std::mem::take(&mut *FONT_PENDING.lock().unwrap_or_else(|e| e.into_inner()));
    fonts.retain(|bytes| !bytes.is_empty());
    if fonts.is_empty() {
        return;
    }
    let Some(list_bytes) = fonts.len().checked_mul(std::mem::size_of::<Cow<'static, [u8]>>()) else {
        crate::log("FontLoader: font list size overflowed");
        requeue_fonts(fonts);
        return;
    };
    // SAFETY: both functions were located in Phoenix's font registration path. The native allocator creates
    // every buffer, and the typed Vec/Cow values are transferred to TextSystem::add_fonts for destruction.
    unsafe {
        let alloc: extern "C" fn(usize, usize) -> *mut u8 = std::mem::transmute(alloc);
        let add_fonts: extern "C-unwind" fn(*const c_void, *mut NativeFontList) -> *mut c_void =
            std::mem::transmute(add_fonts);
        let list = alloc(list_bytes, NATIVE_FONT_ENTRY_ALIGN).cast::<Cow<'static, [u8]>>();
        if list.is_null() {
            crate::log("FontLoader: Phoenix could not allocate the font list");
            requeue_fonts(fonts);
            return;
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
            let bytes = Vec::from_raw_parts(data, bytes.len(), bytes.len());
            list.add(count).write(Cow::Owned(bytes));
            count += 1;
        }
        let mut owned = std::mem::ManuallyDrop::new(Vec::from_raw_parts(list, count, fonts.len()));
        if !add_fonts(text_system, &mut *owned).is_null() {
            crate::log("FontLoader: TextSystem::add_fonts rejected downloaded fonts");
        }
        if let Some(index) = failed_at {
            crate::log("FontLoader: Phoenix could not allocate a font buffer; retrying the remaining fonts");
            requeue_fonts(fonts.into_iter().skip(index).collect());
        }
    }
}

extern "C-unwind" fn resolve_font_detour(text_system: *const c_void, font: *const [u8; 48]) -> usize {
    let orig = RESOLVE_FONT_TRAMP.load(Ordering::Acquire);
    // SAFETY: the located target and detour use the same two-pointer Win64 ABI and scalar return.
    let f: extern "C-unwind" fn(*const c_void, *const [u8; 48]) -> usize = unsafe { std::mem::transmute(orig) };
    let patched = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        TEXT_SYSTEM.store(text_system.cast_mut(), Ordering::Release);
        let overridden = !crate::components::theme_engine::stock_overlay()
            && [&FONT_LOADER_FAMILY, &FONT_LOADER_CODE_FAMILY]
                .iter()
                .any(|slot| !slot.load(Ordering::Acquire).is_null());
        if !overridden || font.is_null() {
            return None;
        }
        // SAFETY: `font` is the reference argument supplied by the located GPUI function.
        let bytes = unsafe { *font };
        let family_bytes: [u8; 24] = bytes[0..24].try_into().ok()?;
        let slot = read_gpui_shared_str(&family_bytes).and_then(|fam| {
            if fam.eq_ignore_ascii_case("gg sans") {
                Some(&FONT_LOADER_FAMILY)
            } else if fam.eq_ignore_ascii_case("gg sans mono") || fam.eq_ignore_ascii_case("monospace") {
                Some(&FONT_LOADER_CODE_FAMILY)
            } else {
                None
            }
        });
        let family = slot?.load(Ordering::Acquire);
        if family.is_null() {
            return None;
        }
        // SAFETY: a family slot points to an immutable leaked `&'static str` published with Release.
        let target_family: &'static str = unsafe { *family };
        let target_family = gpui_inline_shared_str(target_family)?;
        let mut patched = bytes;
        patched[0..24].copy_from_slice(&target_family);
        Some(patched)
    }));
    let result = match patched {
        Ok(Some(patched)) => f(text_system, &patched),
        Ok(None) => f(text_system, font),
        Err(_) => {
            crate::log("FontLoader: detour work panicked; forwarding the original font");
            f(text_system, font)
        }
    };
    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| install_pending_fonts(text_system))).is_err() {
        crate::log("FontLoader: downloaded-font registration panicked after resolving the original font");
    }
    result
}

fn font_loader_enabled(enable: Option<&std::ffi::OsStr>, disable: Option<&std::ffi::OsStr>) -> bool {
    disable != Some(std::ffi::OsStr::new("1")) && enable == Some(std::ffi::OsStr::new("1"))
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
    const DEFAULT_DISABLED: &str =
        "FontLoader: native hook disabled by default; set EQUICORD_ENABLE_FONT_LOADER=1 to opt in";
    const EXPLICITLY_DISABLED: &str = "FontLoader: hook disabled by EQUICORD_DISABLE_FONT_LOADER=1";
    let enable = std::env::var_os("EQUICORD_ENABLE_FONT_LOADER");
    let disable = std::env::var_os("EQUICORD_DISABLE_FONT_LOADER");
    let enabled = font_loader_enabled(enable.as_deref(), disable.as_deref());
    let disabled_status = if disable.as_deref() == Some(std::ffi::OsStr::new("1")) {
        EXPLICITLY_DISABLED
    } else {
        DEFAULT_DISABLED
    };
    run_if_enabled(enabled, disabled_status, || {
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
    })
}

#[cfg(target_arch = "aarch64")]
fn install_enabled(image: &Image) -> String {
    match locate_font_loader(image) {
        Ok(target) => {
            match unsafe { Hook::install(target, resolve_font_detour as *const () as usize, &RESOLVE_FONT_TRAMP) } {
                Ok(h) => {
                    std::mem::forget(h);
                    INSTALLED.store(true, Ordering::Release);
                    settings_model::on_change(on_font_loader_setting_change);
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

#[cfg(target_arch = "x86_64")]
fn install_enabled(image: &Image) -> String {
    match locate_font_loader(image) {
        Ok(target) => match hookable(image, target) {
            Ok(()) => {
                let registration = locate_font_registration(image);
                if let Ok(found) = &registration {
                    FONT_ADD_FONTS.store(found.add_fonts, Ordering::Release);
                    FONT_ALLOC.store(found.alloc, Ordering::Release);
                }
                // SAFETY: the candidate validator checks the observed argument layout; hookable checks two arguments.
                match unsafe { Hook::install(target, resolve_font_detour as *const () as usize, &RESOLVE_FONT_TRAMP) } {
                    Ok(h) => {
                        std::mem::forget(h);
                        INSTALLED.store(true, Ordering::Release);
                        settings_model::on_change(on_font_loader_setting_change);
                        let registration = registration.map_or_else(
                            |error| format!("only installed fonts work: {error}"),
                            |found| {
                                format!(
                                    "downloaded fonts go through TextSystem::add_fonts at {:#x}",
                                    found.add_fonts - image.base
                                )
                            },
                        );
                        format!(
                            "FontLoader: hooked TextSystem::resolve_font at {:#x}, {registration}",
                            target - image.base
                        )
                    }
                    Err(error) => {
                        FONT_ADD_FONTS.store(0, Ordering::Release);
                        FONT_ALLOC.store(0, Ordering::Release);
                        format!("FontLoader: hook failed: {error}")
                    }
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
    fn disabling_font_loader_does_not_run_hook_installation() {
        let called = std::cell::Cell::new(false);
        let status = run_if_enabled(false, "disabled by default", || {
            called.set(true);
            "hook installed".to_owned()
        });
        assert_eq!(status, "disabled by default");
        assert!(!called.get());
    }

    #[test]
    fn font_loader_is_opt_in_and_explicit_disable_takes_precedence() {
        use std::ffi::OsStr;

        assert!(!font_loader_enabled(None, None));
        assert!(font_loader_enabled(Some(OsStr::new("1")), None));
        assert!(!font_loader_enabled(Some(OsStr::new("1")), Some(OsStr::new("1"))));
        assert!(!font_loader_enabled(Some(OsStr::new("true")), None));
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
    fn cow_and_vec_layout_matches_the_located_phoenix_font_registration() {
        assert_eq!(std::mem::size_of::<Cow<'static, [u8]>>(), NATIVE_FONT_ENTRY_SIZE);
        assert_eq!(std::mem::align_of::<Cow<'static, [u8]>>(), NATIVE_FONT_ENTRY_ALIGN);

        let mut fonts = NativeFontList::with_capacity(2);
        fonts.push(Cow::Owned(vec![1u8, 2, 3]));
        // SAFETY: this test deliberately reads the three-word Vec header passed through the native ABI.
        let header = unsafe { std::slice::from_raw_parts((&fonts as *const NativeFontList).cast::<usize>(), 3) };
        assert_eq!(header, [fonts.capacity(), fonts.as_ptr() as usize, fonts.len()]);
    }

    #[test]
    fn font_data_is_limited_to_supported_ttf_and_otf_signatures() {
        assert!(is_font_data(b"\0\x01\0\0font"));
        assert!(is_font_data(b"OTTOfont"));
        assert!(!is_font_data(b"<html>"));
        assert!(!is_font_data(b"OT"));
    }

    #[test]
    fn resolver_arguments_follow_the_host_x64_abi() {
        assert_eq!(resolve_font_arguments(Abi::Win64), Ok([Register::RCX, Register::RDX]));
        assert_eq!(resolve_font_arguments(Abi::SysV), Ok([Register::RDI, Register::RSI]));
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
        assert_eq!(publish_font_family(&FONT_LOADER_FAMILY, "nobody sans"), Ok(()));
        let first = FONT_LOADER_FAMILY.load(Ordering::Acquire);
        for index in 0..1000 {
            let _ = publish_font_family(&FONT_LOADER_FAMILY, &format!("nobody sans {index}"));
        }
        assert_eq!(publish_font_family(&FONT_LOADER_FAMILY, "nobody sans"), Ok(()));
        assert_eq!(FONT_LOADER_FAMILY.load(Ordering::Acquire), first);
        assert_eq!(
            publish_font_family(&FONT_LOADER_FAMILY, "nobody serif"),
            Err(FamilyRefused::Full(PoolFull))
        );
        assert_eq!(FONT_FAMILIES.lock().unwrap().len(), MOST_FONT_FAMILIES);
    }

    #[test]
    fn a_family_name_that_does_not_fit_inline_storage_is_refused() {
        let name = "n".repeat(MOST_FONT_FAMILY_BYTES + 1);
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
            let resolve_font =
                locate_font_loader(&image).and_then(|target| super::super::locate::x86_entry(&image, target, 2));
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
                locate_font_loader(&image).unwrap_err(),
                "ARM64 argument forwarding validation is not available"
            );
        }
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

            let args_check = crate::utils::arguments::forwards(&image, candidate, 2);
            println!("  forwards(2): {:?}", args_check);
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
}
