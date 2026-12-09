//! `hopper-host`: serves this machine's screen to Hopper clients on the
//! tailnet, with no window. The `hopper` app can host too (Settings ›
//! "Let other machines control this one", or headless with `hopper --host`);
//! this binary stays for servers and scripts.
//!
//! ```text
//! hopper-host [--test-pattern] [--port 9010] [--fps 60] [--bitrate MBPS] [--hevc]
//!             [--display N] [--allow-any] [--bind ADDR]
//! ```

use hopper_host::service::{self, Parsed};

const USAGE: &str = "hopper-host: stream this machine's screen to Hopper clients on your tailnet";

fn main() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();
    let args = match service::parse_args(std::env::args().skip(1)) {
        Ok(Parsed::Run(a)) => a,
        Ok(Parsed::Help) => {
            println!("{USAGE}\n\n{}", service::USAGE);
            std::process::exit(0);
        }
        Err(e) => {
            eprintln!("{e}\n\n{USAGE}\n\n{}", service::USAGE);
            std::process::exit(2);
        }
    };
    #[cfg(windows)]
    hopper_host::win::keep_mta_alive();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    if let Err(e) = rt.block_on(service::run(args, |_| {}, async {
        let _ = tokio::signal::ctrl_c().await;
    })) {
        log::error!("{e}");
        std::process::exit(1);
    }
}
