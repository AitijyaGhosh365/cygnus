mod client;
mod daemon;
mod proto;
mod term;
mod tree;

use anyhow::Result;

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("--daemon") => daemon::run(),
        Some("ls") | Some("list") => client::list_cli(),
        Some("attach") => client::attach_cli(args.get(1).map(String::as_str)),
        Some("new") => client::new_cli(args.get(1).map(String::as_str)),
        Some("kill") => client::kill_cli(args.get(1).map(String::as_str)),
        Some("stop") => client::stop_cli(),
        Some("-h") | Some("--help") => {
            println!(
                "cygnus — a small terminal session dock\n\n\
                 usage:\n  cygnus                 open the session list\n  cygnus ls              list sessions\n  \
                 cygnus new [name]      create a session\n  cygnus attach <name>   attach directly\n  \
                 cygnus kill <name>     kill a session\n\n\
                 in a session: Ctrl-] detaches"
            );
            Ok(())
        }
        _ => client::run_tui(),
    }
}
