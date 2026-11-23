#![no_std]
#![no_main]

#[unsafe(no_mangle)]
static mut STACK: [u8; 1 << 20] = [0u8; _];

core::arch::global_asm! {
    cfg_select! {
        target_arch = "aarch64" => {
            r#"
                .global _start
                _start:
                    adr x0, STACK
                    add sp, x0, 1 * 1024 * 1024
                    b main
            "#
        }
        target_arch = "x86_64" => {
            r#"
                .global _start
                _start:
                    lea rsp, [STACK + rip]
                    add rsp, 1 * 1024 * 1024
                    jmp main
            "#
        }
    }
}

#[unsafe(no_mangle)]
fn main() {
    let stack = &raw mut STACK;
    core::hint::black_box(&stack);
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
