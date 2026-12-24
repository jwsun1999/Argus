#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[global_allocator]
static ALLOCATOR: argus_native::CountingAllocator = argus_native::CountingAllocator::new();

fn main() -> anyhow::Result<()> {
    if let Some(code) = argus_native::mem_reduct_bridge::run_exec_mode() {
        std::process::exit(code);
    }
    ALLOCATOR.register();
    argus_native::run()
}
