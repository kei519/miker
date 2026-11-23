#![no_std]
#![no_main]

use core::{
    cmp,
    mem::{self, MaybeUninit},
    slice,
};

use primitives::elf::{Elf64, SegmentType};
use uefi::{
    CStr16,
    boot::{AllocateType, MemoryType, SearchType},
    data_types::PhysicalAddress,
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

type KernelEntry = cfg_select! {
    target_arch = "x86_64" => {
       extern "sysv64" fn() -> !
    }
    _ => {
        extern "C" fn() -> !
    }
};

#[entry]
fn main() -> Status {
    uefi::helpers::init().unwrap();
    let kernel = actual_main();
    println!("{kernel:x?}");
    // SAFETY:
    let _ = unsafe { boot::exit_boot_services(Some(MemoryType::LOADER_DATA)) };
    kernel();
}

fn actual_main() -> KernelEntry {
    let image_handle = boot::open_protocol_exclusive::<LoadedImage>(boot::image_handle()).unwrap();
    let mut fs_handle =
        boot::open_protocol_exclusive::<SimpleFileSystem>(image_handle.device().unwrap()).unwrap();
    let mut root = fs_handle.open_volume().unwrap();

    // Acquire the handle of kernel image.
    let kernel_path = env!("KERNEL_INSTALL_PATH");
    let mode = FileMode::Read;
    let attr = FileAttribute::empty();
    let mut file_handle = root.open(cstr16!("."), mode, attr).unwrap();
    for item in kernel_path.split('/') {
        let Some(mut dir) = file_handle.into_directory() else {
            panic!("One of node to {} is a file", kernel_path);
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
    let Some(mut kernel) = file_handle.into_regular_file() else {
        panic!("{} is not a file", kernel_path);
    };

    // Read kernel image to heap.
    let kernel_file_size = {
        let mut kernel_fle_info_buf = [0u8; 512];
        let kernel_file_info = kernel
            .get_info::<FileInfo>(&mut kernel_fle_info_buf)
            .unwrap();
        kernel_file_info.file_size() as usize
    };
    let kernel_size_in_page = kernel_file_size.div_ceil(boot::PAGE_SIZE);
    let kernel_read_buf_ptr = boot::allocate_pages(
        AllocateType::AnyPages,
        MemoryType::BOOT_SERVICES_DATA,
        kernel_size_in_page,
    )
    .unwrap();
    // SAFETY: allocated
    let kernel_read_buf = unsafe {
        slice::from_raw_parts_mut(
            kernel_read_buf_ptr.as_ptr(),
            kernel_size_in_page * boot::PAGE_SIZE,
        )
    };
    let read_size = kernel.read(kernel_read_buf).unwrap();
    let elf = Elf64::new(&kernel_read_buf[..read_size]).unwrap();
    println!("{elf:#?}");
    for seg in elf.segments() {
        let seg = seg.unwrap();
        println!(
            "{:016x}..{:016x} (align: {:x}): {:x?} {:?} (file_size: {})",
            seg.vaddr,
            seg.vaddr + seg.mem_size,
            seg.align,
            seg.ty,
            seg.flags,
            seg.data.len()
        );
    }
    let (start, end) = elf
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
    let (start, end) = (
        start / (boot::PAGE_SIZE as u64) * boot::PAGE_SIZE as u64,
        end.next_multiple_of(boot::PAGE_SIZE as u64),
    );

    let rng_handle = {
        let mut buf = [MaybeUninit::uninit(); 16];
        match boot::locate_handle(SearchType::from_proto::<Rng>(), &mut buf) {
            Ok(handles) => handles.first().copied(),
            Err(e) if e.status() == Status::NOT_FOUND => None,
            Err(e) => panic!("{e}"),
        }
    };

    let allocate_type = if let Some(rng_handle) = rng_handle {
        let mut rng = boot::open_protocol_exclusive::<Rng>(rng_handle).unwrap();
        let mut rand_bytes = [0u8; mem::size_of::<u64>()];
        rng.get_rng(None, &mut rand_bytes).unwrap();
        let rand = PhysicalAddress::from_ne_bytes(rand_bytes);
        start_page((end - start) as usize / boot::PAGE_SIZE, rand)
    } else {
        AllocateType::AnyPages
    };

    let page = boot::allocate_pages(
        allocate_type,
        MemoryType::BOOT_SERVICES_CODE,
        (end - start) as usize / boot::PAGE_SIZE,
    )
    .unwrap();
    println!(
        "kernel phys base: {:x?}..{:x}",
        page,
        page.addr().saturating_add((end - start) as usize),
    );
    let (start, end) = (start as usize, end as usize);
    // SAFETY:
    let kernel_space = unsafe { slice::from_raw_parts_mut(page.as_ptr(), end - start) };
    for seg in elf.segments() {
        let seg = seg.unwrap();
        if seg.ty != SegmentType::LOAD {
            continue;
        }

        let seg_start = seg.vaddr as usize;
        let copy_end = seg_start + seg.data.len();
        kernel_space[seg_start - start..copy_end - start].copy_from_slice(seg.data);
        kernel_space[copy_end - start..].fill(0);
    }
    // SAFETY:
    let entry = unsafe {
        kernel_space
            .as_ptr()
            .add(elf.entry().unwrap().get() as usize - start)
    };
    // SAFETY:
    unsafe { mem::transmute(entry) }
}

fn start_page(page_count: usize, rand: u64) -> AllocateType {
    let mut mem_map = boot::memory_map(MemoryType::BOOT_SERVICES_DATA).unwrap();
    mem_map.sort();
    let mut conventionals = mem_map
        .entries()
        .filter(|desc| desc.ty == MemoryType::CONVENTIONAL);

    let mut total_cadidates = 0;
    for desc in conventionals.clone() {
        total_cadidates += desc.page_count.saturating_sub(page_count as u64);
    }
    if total_cadidates == 0 {
        return AllocateType::AnyPages;
    }

    let selected = rand % total_cadidates;
    let mut skipped = 0;
    conventionals
        .find_map(|&desc| {
            let index = selected - skipped;
            if index < desc.page_count {
                Some(AllocateType::Address(
                    desc.phys_start + index * boot::PAGE_SIZE as u64,
                ))
            } else {
                skipped += desc.page_count;
                None
            }
        })
        .unwrap()
}
