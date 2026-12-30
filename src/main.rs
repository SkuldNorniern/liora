use std::env;

#[global_allocator]
static MEMORY: liora::memory::SmallBlocks = liora::memory::SmallBlocks;

fn main() {
    let args: Vec<String> = env::args().collect();
    // Nested source needs more stack than the first thread has.
    let run = move || liora::cli::run(&args).map_err(|e| eprintln!("error: {e}")).is_ok();
    let done = std::thread::Builder::new().stack_size(64 << 20).spawn(run).map(|thread| thread.join());
    if !matches!(done, Ok(Ok(true))) {
        std::process::exit(1);
    }
}
