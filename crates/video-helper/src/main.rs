#![deny(clippy::undocumented_unsafe_blocks)]
#![warn(unsafe_op_in_unsafe_fn)]

fn main() -> std::process::ExitCode {
    match dl_video_helper::run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("dl-video-helper: {error}");
            dl_video_helper::exit_code(&error)
        }
    }
}
