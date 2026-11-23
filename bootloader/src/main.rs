#![no_std]
#![no_main]

use core::{
    cmp,
    mem::{self, MaybeUninit},
    slice,
};

use arch::KernelEntry;
use primitives::elf::{Elf64, SegmentType, Type as ElfType};
use uefi::{
    CStr16,
    boot::{AllocateType, MemoryType, SearchType},
    mem::memory_map::{MemoryMap as _, MemoryMapMut as _},
    prelude::*,
    println,
    proto::{
        loaded_image::LoadedImage,
        media::{
            file::{File, FileAttribute, FileInfo, FileMode},
            fs::SimpleFileSystem,
        },
        rng::Rng,
    },
};

#[cfg(not(target_pointer_width = "64"))]
compile_error!("Non 64-bit pointer width target is not supported");

const PAGE_SIZE_IN_U64: u64 = boot::PAGE_SIZE as u64;

#[entry]
fn main() -> Status {
    uefi::helpers::init().unwrap();
    let kernel_entry = load_elf(env!("KERNEL_INSTALL_PATH"));

    #[cfg(debug_assertions)]
    println!("kernel_entry: {kernel_entry:p}");

    println!("Kernel loading succeeded");
    println!("Exit boot services and jump to kernel");

    // SAFETY:
    let _ = unsafe { boot::exit_boot_services(Some(MemoryType::LOADER_DATA)) };
    kernel_entry();
}

/// Load an ELF file installed in the boot image.
///
/// # Arguments
///
/// * `elf_path` - An ELF file path relative to the boot image root. This must be unix like, i.e.
///   the separator is '`/`'.
// TODO: Add error handlings.
fn load_elf(elf_path: &str) -> KernelEntry {
    let boot_image_handle =
        boot::open_protocol_exclusive::<LoadedImage>(boot::image_handle()).unwrap();
    let mut fs_handle =
        boot::open_protocol_exclusive::<SimpleFileSystem>(boot_image_handle.device().unwrap())
            .unwrap();
    let mut root = fs_handle.open_volume().unwrap();

    // Acquire the handle of the ELF file.
    let mode = FileMode::Read;
    let attr = FileAttribute::empty();
    let mut file_handle = root.open(cstr16!("."), mode, attr).unwrap();
    for item in elf_path.split('/') {
        let Some(mut dir) = file_handle.into_directory() else {
            panic!("One of node to {} is a file", elf_path);
        };
        let mut name_buf = [0u16; 64];
        let child_handle = dir
            .open(
                CStr16::from_str_with_buf(item, &mut name_buf).unwrap(),
                FileMode::Read,
                FileAttribute::empty(),
            )
            .unwrap();
        file_handle = child_handle;
    }
    let Some(mut file) = file_handle.into_regular_file() else {
        panic!("{} is not a file", elf_path);
    };

    // Read the file to heap.
    let file_size = {
        let mut fle_info_buf = [0u8; 512];
        let file_info = file.get_info::<FileInfo>(&mut fle_info_buf).unwrap();
        file_info.file_size() as usize
    };
    let file_size_in_page = file_size.div_ceil(boot::PAGE_SIZE);
    let buf_ptr = boot::allocate_pages(
        AllocateType::AnyPages,
        MemoryType::BOOT_SERVICES_DATA,
        file_size_in_page,
    )
    .unwrap();
    // SAFETY: allocated
    let buf =
        unsafe { slice::from_raw_parts_mut(buf_ptr.as_ptr(), file_size_in_page * boot::PAGE_SIZE) };
    let read_size = file.read(buf).unwrap();
    debug_assert_eq!(file_size, read_size);

    let elf = Elf64::new(&buf[..read_size]).unwrap();
    if elf.ty() != ElfType::EXEC {
        panic!("The specified ELF \"{}\" is not executable", elf_path);
    }
    let (load_start, load_end) = elf
        .segments()
        .fold((u64::MAX, u64::MIN), |(start, end), seg| {
            let seg = seg.unwrap();
            if seg.ty != SegmentType::LOAD {
                (start, end)
            } else {
                (
                    cmp::min(start, seg.vaddr),
                    cmp::max(end, seg.vaddr + seg.mem_size),
                )
            }
        });
    if load_end <= load_start {
        panic!("The specified ELF \"{}\" has no LOAD segments", elf_path);
    }
    // Align to the page size.
    let (load_start, load_end) = (
        load_start / (PAGE_SIZE_IN_U64) * PAGE_SIZE_IN_U64,
        load_end.checked_next_multiple_of(PAGE_SIZE_IN_U64).unwrap(),
    );
    let page_count = (load_end - load_start) as usize / boot::PAGE_SIZE;

    // When the environement provides random number generator protocol, we randomize the physical
    // address to load the ELF.
    let rng_handle = {
        let mut buf = [MaybeUninit::uninit(); 16];
        match boot::locate_handle(SearchType::from_proto::<Rng>(), &mut buf) {
            Ok(handles) => handles.first().copied(),
            Err(e) if e.status() == Status::NOT_FOUND => None,
            Err(e) => panic!("{e}"),
        }
    };

    let allocation_type = if let Some(rng_handle) = rng_handle {
        #[cfg(debug_assertions)]
        {
            println!("Some RNG handles are found");
            println!(
                "\"{}\" would be loaded to a random physical address",
                elf_path
            )
        }

        let mut rng = boot::open_protocol_exclusive::<Rng>(rng_handle).unwrap();
        let mut rand_bytes = [0u8; mem::size_of::<u64>()];
        // REVIEW: What algorithm should we use?
        rng.get_rng(None, &mut rand_bytes).unwrap();
        let rand = u64::from_ne_bytes(rand_bytes);
        find_random_start_page(page_count, rand)
    } else {
        #[cfg(debug_assertions)]
        println!("No RNG handle is found");

        AllocateType::AnyPages
    };

    let load_page =
        boot::allocate_pages(allocation_type, MemoryType::BOOT_SERVICES_CODE, page_count).unwrap();
    let load_start = load_start as usize;
    // SAFETY:
    let load_space =
        unsafe { slice::from_raw_parts_mut(load_page.as_ptr(), page_count * boot::PAGE_SIZE) };
    // Place the segments to the proper locations.
    for seg in elf.segments() {
        let seg = seg.unwrap();
        if seg.ty != SegmentType::LOAD {
            continue;
        }

        let seg_start = seg.vaddr as usize - load_start;
        let seg_end = (seg.vaddr + seg.mem_size) as usize - load_start;
        let copy_end = seg_start + seg.data.len();
        load_space[seg_start..copy_end].copy_from_slice(seg.data);
        load_space[copy_end..seg_end].fill(0);
    }

    #[cfg(debug_assertions)]
    {
        let base = load_page.as_ptr().addr();
        println!(
            "\"{}\" is loaded to 0x{:x}..0x{:x}",
            elf_path,
            base,
            base + page_count * boot::PAGE_SIZE,
        );
    }

    // SAFETY:
    let entry = unsafe {
        load_space
            .as_ptr()
            .add(elf.entry().unwrap().get() as usize - load_start)
    };
    // SAFETY:
    unsafe { mem::transmute(entry) }
}

/// Find a page beggining of free `page_count` pages with random `rand`.
fn find_random_start_page(page_count: usize, rand: u64) -> AllocateType {
    // The finding strategy is following:
    //
    // 1. Count pages followed by enough pages.
    // 2. Decide a page by count and rand.

    // Collect free pages.
    let mut mem_map = boot::memory_map(MemoryType::BOOT_SERVICES_DATA).unwrap();
    mem_map.sort();
    let mut conventionals = mem_map
        .entries()
        .filter(|desc| desc.ty == MemoryType::CONVENTIONAL);

    // Count pages met the condition.
    let candidates_count = conventionals.clone().fold(0, |count, desc| {
        count + desc.page_count.saturating_sub(page_count as u64)
    });
    if candidates_count == 0 {
        // There is no page met the condition.
        return AllocateType::AnyPages;
    }

    let selected = rand % candidates_count;
    let mut skipped = 0;
    conventionals
        .find_map(|desc| {
            let index = selected - skipped;
            if index < desc.page_count {
                Some(AllocateType::Address(
                    desc.phys_start + index * PAGE_SIZE_IN_U64,
                ))
            } else {
                skipped += desc.page_count;
                None
            }
        })
        // unwrap always succeeds because selected is less than candidates_count.
        .unwrap()
}
