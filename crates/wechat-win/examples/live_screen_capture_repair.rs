use werc_wechat_win::screen_capture;
fn main() {
    match screen_capture::repair() {
        Ok(result) => {
            println!("protected_processes={}", result.protected_processes);
            println!("repaired_windows={}", result.repaired_windows);
            for (index, window) in result.windows.iter().enumerate() {
                println!(
                    "window{} minimized={} state={:?}",
                    index + 1,
                    window.minimized,
                    window.state
                );
            }
        }
        Err(error) => {
            eprintln!("{}: {}", error.code, error.message);
            std::process::exit(1);
        }
    }
}
