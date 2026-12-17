//! Route patched GPUI element allocations to the arena the host clears at frame end.

use anyhow::{Context, Result, ensure};
use dioxus_devtools::subsecond;
use libloading::Library;
use memmap2::Mmap;
use object::{Object, ObjectSection, ObjectSymbol};
use std::{fs::File, mem, path::Path};

/// Darwin's thread-local descriptor from mach-o/loader.h. dyld fills in the
/// key and offset; the thunk uses them to find storage on the calling thread.
#[repr(C)]
struct TlvDescriptor {
    thunk: usize,
    key: usize,
    offset: usize,
}

pub(super) struct FrameArena {
    symbol: String,
    host: *const TlvDescriptor,
}

impl FrameArena {
    pub(super) fn new() -> Result<Self> {
        let exe = image(&std::env::current_exe()?)?;
        let exe = object::File::parse(&*exe)?;
        let entry = arena_symbol(&exe)?.context("GPUI frame arena symbol is missing from the executable")?;
        let host = runtime_address(&exe, entry.address(), subsecond::aslr_reference())?;
        Ok(Self { symbol: entry.name()?.to_owned(), host })
    }

    /// Hold the image open until Subsecond takes its own reference to it.
    pub(super) fn prepare_patch(&self, path: &Path) -> Result<Option<Library>> {
        let patch = image(path)?;
        let patch = object::File::parse(&*patch)?;
        let Some(entry) = arena_symbol(&patch)? else { return Ok(None) };
        ensure!(entry.name()? == self.symbol, "the patch changed GPUI's frame arena; restart required");

        // Load before handing the jump table to Subsecond, so no patched
        // render code can access the patch's copy of the thread-local first.
        let library = unsafe { Library::new(path) }?;
        let main = unsafe { *library.get::<*const ()>(b"main")? };
        let target = runtime_address(&patch, entry.address(), main as usize)?;

        // Both addresses are validated writable Mach-O TLV descriptors in
        // loaded images of this build. Keep the patch's thunk and change only
        // the storage identity. GPUI renders on the main thread, and the
        // patched code cannot run until after this method returns.
        unsafe {
            let host = &*self.host;
            ensure!(host.thunk != 0 && (*target).thunk == host.thunk, "unexpected GPUI arena TLS initializer");
            (*target).key = host.key;
            (*target).offset = host.offset;
        }
        Ok(Some(library))
    }
}

fn image(path: &Path) -> Result<Mmap> {
    let file = File::open(path).with_context(|| format!("open {}", path.display()))?;
    // Executable and patch files are finished linker outputs; Dioxus writes
    // subsequent patches to different paths.
    Ok(unsafe { Mmap::map(&file) }?)
}

fn arena_symbol<'data, 'file>(image: &'file object::File<'data>) -> Result<Option<object::Symbol<'data, 'file>>> {
    let mut symbols = image.symbols().filter(|symbol| {
        symbol.name().is_ok_and(|name| {
            name.contains("gpui6window13ELEMENT_ARENA") && name.contains("__RUST_STD_INTERNAL_VAL") && !name.ends_with("$tlv$init")
        })
    });
    let Some(symbol) = symbols.next() else { return Ok(None) };
    ensure!(symbols.next().is_none(), "more than one GPUI arena symbol in the same image");
    let section = image.section_by_index(symbol.section_index().context("GPUI arena has no section")?)?;
    ensure!(
        section.name()? == "__thread_vars"
            && section.segment_name()? == Some("__DATA")
            && symbol.address() >= section.address()
            && symbol.address() - section.address() + mem::size_of::<TlvDescriptor>() as u64 <= section.size(),
        "GPUI arena is not in a writable TLS descriptor section"
    );
    Ok(Some(symbol))
}

fn runtime_address(image: &object::File<'_>, symbol: u64, main: usize) -> Result<*mut TlvDescriptor> {
    let base = image.symbols().find(|symbol| symbol.name() == Ok("_main")).context("missing Mach-O main symbol")?.address();
    let offset = usize::try_from(symbol.checked_sub(base).context("GPUI arena appears before main")?)?;
    let address = main.checked_add(offset).context("GPUI arena address overflow")?;
    ensure!(main != 0 && address % mem::align_of::<TlvDescriptor>() == 0, "invalid GPUI arena address");
    Ok(address as *mut TlvDescriptor)
}
