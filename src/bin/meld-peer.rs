//! `meld-peer`: an always-on device that holds everyone's items and passes them on, for devices
//! that are rarely on at the same time. By default it stores [`meld::Heads`] items without
//! reading them, so one peer serves any app or game; `--kind doc` holds [`meld::Doc`] records
//! instead (apps whose records merge field by field).
//!
//! ```text
//! meld-peer --home DIR [--kind heads|doc] [--no-relays]
//! ```
//!
//! It keeps its key, trusted devices and store in DIR, prints a one-time pairing ticket (and
//! writes it to DIR/ticket), and writes a fresh ticket each time one is used. Pair a device
//! with that ticket once; from then on the device syncs with the peer whenever it syncs.

use meld::home::Home;
use meld::net::Relays;
use meld::peer::serve;
use meld::{Doc, Heads};

#[tokio::main]
async fn main() -> std::io::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let dir = args
        .iter()
        .position(|a| a == "--home")
        .and_then(|i| args.get(i + 1))
        .ok_or_else(|| {
            std::io::Error::other("usage: meld-peer --home DIR [--kind heads|doc] [--no-relays]")
        })?;
    let kind = args
        .iter()
        .position(|a| a == "--kind")
        .and_then(|i| args.get(i + 1))
        .map_or("heads", String::as_str);
    let relays = if args.iter().any(|a| a == "--no-relays") {
        Relays::Disabled
    } else {
        Relays::Default
    };
    let home = Home::new(dir);
    match kind {
        "heads" => serve::<Heads>(&home, relays).await,
        "doc" => serve::<Doc>(&home, relays).await,
        other => Err(std::io::Error::other(format!("unknown --kind {other}"))),
    }
}
