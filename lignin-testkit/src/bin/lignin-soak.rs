//! Runs the soak; see `lignin_testkit::bench::soak`.

use std::process::ExitCode;

fn main() -> ExitCode {
    #[cfg(grovedb_engine_seam)]
    {
        let args: Vec<String> = std::env::args().skip(1).collect();
        match lignin_testkit::bench::soak::cli::main_with(&args) {
            Ok((output, code)) => {
                print!("{output}");
                ExitCode::from(code as u8)
            }
            Err(error) => {
                eprintln!("lignin-soak: {error}");
                ExitCode::from(3)
            }
        }
    }
    // The soak runs on LigninDB, which the engine the golden corpus is
    // pinned to does not have.
    #[cfg(not(grovedb_engine_seam))]
    {
        eprintln!("lignin-soak needs a GroveDB with the Engine seam");
        ExitCode::from(3)
    }
}
