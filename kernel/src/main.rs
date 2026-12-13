#![no_std]
#![no_main]

use core::{cell::UnsafeCell, mem};

#[cfg_attr(
    any(target_arch = "aarch64", target_arch = "x86_64"),
    repr(align(4096))
)]
struct Stack<const SIZE: usize>(UnsafeCell<[u8; SIZE]>);

impl<const SIZE: usize> Stack<SIZE> {
    pub const fn zero() -> Self {
        // SAFETY: The all-zero byte pattern is valid because it is just an array of u8.
        Self(UnsafeCell::new(unsafe { mem::zeroed() }))
    }
}

// SAFETY: There is no methods allowing change values.
unsafe impl<const SIZE: usize> Sync for Stack<SIZE> {}

#[unsafe(no_mangle)]
static STACK: Stack<{ 1 << 20 }> = Stack::<_>::zero();

core::arch::global_asm! {
    cfg_select! {
        target_arch = "aarch64" => {
            r#"
                .global _start
                _start:
                    adr x0, STACK
                    add sp, x0, 1 * 1024 * 1024
                    b init
            "#
        }
        target_arch = "x86_64" => {
            r#"
                .global _start
                _start:
                    lea rsp, [STACK + rip]
                    add rsp, 1 * 1024 * 1024
                    jmp init
            "#
        }
    }
}

#[unsafe(no_mangle)]
fn init() {
    loop {
        arch::hlt();
    }
}

#[panic_handler]
fn panic_handler(_: &core::panic::PanicInfo<'_>) -> ! {
    loop {
        arch::hlt();
    }
}
