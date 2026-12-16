//! Sends a file or folder from one process to another on this computer, and measures it.
//!
//! ```sh
//! cargo run --release -p file-transfer --example speed -- <file or folder> [<empty folder>]
//! ```
//!
//! Without a second folder, the copy goes to a temporary one and is removed afterwards.
//! Everything stays on 127.0.0.1, with certificates made for the occasion.

use file_transfer::{End, OfferOptions, ProgressWatch, Session};
use peer_link::{Config, Endpoint, Fingerprint, Identity, Traffic};
use std::{
    collections::HashSet,
    error::Error,
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Instant,
};

const RECEIVE: &str = "--receive";

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        [RECEIVE, certificate, sender, target] => {
            receive(Path::new(certificate), sender.parse()?, Path::new(target)).await
        }
        [source] => {
            let target = tempfile::tempdir()?;
            send(source.into(), target.path()).await
        }
        [source, target] => send(source.into(), Path::new(target)).await,
        _ => Err("usage: speed <file or folder> [<empty folder>]".into()),
    }
}

fn endpoint(identity: Identity, peer: Fingerprint) -> Result<Endpoint, Box<dyn Error>> {
    Ok(Endpoint::new(Config {
        listen: "127.0.0.1:0".parse()?,
        identity,
        allowed: HashSet::from([peer]),
        traffic: Traffic::Background,
    })?)
}

async fn send(source: PathBuf, target: &Path) -> Result<(), Box<dyn Error>> {
    let certificates = tempfile::tempdir()?;
    let mut identities = Vec::new();
    for name in ["sender", "receiver"] {
        let certificate =
            webrtc_dtls::crypto::Certificate::generate_self_signed(["ignored".to_owned()])?;
        let path = certificates.path().join(name);
        std::fs::write(&path, certificate.serialize_pem())?;
        identities.push((Identity::load(&path)?, path));
    }
    let (receiver, receiver_file) = identities.pop().ok_or("no certificate")?;
    let (sender, _) = identities.pop().ok_or("no certificate")?;

    let mut process = Command::new(std::env::current_exe()?)
        .arg(RECEIVE)
        .arg(receiver_file)
        .arg(sender.fingerprint().to_string())
        .arg(target)
        .stdout(Stdio::piped())
        .spawn()?;
    let mut line = String::new();
    BufReader::new(process.stdout.take().ok_or("no output")?).read_line(&mut line)?;

    let fingerprint = receiver.fingerprint();
    let endpoint = endpoint(sender, fingerprint)?;
    let connection = endpoint.dial(line.trim().parse()?, fingerprint).await?;
    let session = Session::new(connection);
    let start = Instant::now();
    let offer = session.offer(vec![source], OfferOptions::default()).await?;
    println!("offered after {:?}", start.elapsed());
    tokio::spawn(show(offer.progress()));
    let end = offer.ended().await;
    let (time, amount) = (start.elapsed(), offer.amount());
    println!(
        "{end}: {} files, {:.1} MB in {time:.2?}, {:.0} MB/s; left out: {}",
        amount.files,
        amount.bytes as f64 / 1e6,
        amount.bytes as f64 / 1e6 / time.as_secs_f64(),
        offer.left_out().len()
    );
    let status = process.wait()?;
    match end {
        End::Done if status.success() => Ok(()),
        _ => Err("the transfer failed".into()),
    }
}

async fn show(mut progress: ProgressWatch) {
    let mut count = 0;
    while let Some(progress) = progress.next().await {
        count += 1;
        if count % 10 == 0 {
            let (total, speed) = (progress.total, progress.bytes_per_second);
            println!(
                "{:.0} of {:.0} MB, {} of {} files, {:.0} MB/s",
                total.bytes as f64 / 1e6,
                total.total_bytes as f64 / 1e6,
                total.files,
                total.total_files,
                speed as f64 / 1e6
            );
        }
    }
}

async fn receive(
    certificate: &Path,
    sender: Fingerprint,
    target: &Path,
) -> Result<(), Box<dyn Error>> {
    // what an earlier run left behind if it was killed
    file_transfer::clean_up(target)?;
    let endpoint = endpoint(Identity::load(certificate)?, sender)?;
    println!("{}", endpoint.local_addr()?);
    let connection = endpoint.accept().await.ok_or("no connection")?;
    let session = Session::new(connection);
    let offer = session.next_offer().await.ok_or("no offer")?;
    let saved = offer.save_into(target, |_, _| true).await?;
    for saved in saved {
        let missing = saved.result?.missing.len();
        if missing > 0 {
            return Err(format!("{missing} files are missing").into());
        }
    }
    endpoint.close().await;
    Ok(())
}
