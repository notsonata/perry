use std::collections::HashSet;

use peer_link::{Config, Connection, Endpoint, Identity, Traffic};
use tokio::time::sleep;

use super::*;

/// two devices that are connected, here and there
pub async fn connected() -> ([Endpoint; 2], [Connection; 2]) {
    let certificate = || {
        let new = webrtc_dtls::crypto::Certificate::generate_self_signed(["ignored".to_owned()]);
        Identity::from_pem(&new.unwrap().serialize_pem()).unwrap()
    };
    let (one, other) = (certificate(), certificate());
    let known = [other.fingerprint(), one.fingerprint()];
    let mut allowed = known.into_iter();
    let [one, other] = [one, other].map(|identity| {
        let config = Config {
            listen: "127.0.0.1:0".parse().unwrap(),
            identity,
            allowed: HashSet::from([allowed.next().unwrap()]),
            traffic: Traffic::Background,
        };
        Endpoint::new(config).unwrap()
    });
    let address = other.local_addr().unwrap();
    let here = one.dial(address, other.fingerprint()).await.unwrap();
    let there = other.accept().await.unwrap();
    ([one, other], [here, there])
}

static BEGUN: AtomicU32 = AtomicU32::new(0);

/// The first one fails with its second picture, and the third one does not begin.
struct Failing(u32);

impl Encode for Failing {
    type Picture = ();

    fn start(_: Size, _: u32, _: Done) -> Result<Self, String> {
        match BEGUN.fetch_add(1, Relaxed) {
            2 => Err("it cannot".to_owned()),
            _ => Ok(Self(0)),
        }
    }

    fn set_rate(&mut self, _: u32) -> Result<(), String> {
        Ok(())
    }

    fn encode(&mut self, (): &(), _: bool) -> Result<(), String> {
        self.0 += 1;
        match self.0 {
            2 => Err("it broke".to_owned()),
            _ => Ok(()),
        }
    }
}

#[tokio::test]
async fn an_encoder_that_fails_is_replaced_and_told_if_that_fails_too() {
    let (_ends, [to, _there]) = connected().await;
    let audience = Arc::<Audience>::default();
    audience.set(vec![Arc::new(Film::new(to, Arc::default(), Size::ALL[0]))]);
    let mut encoders = Encoders::<Failing>::new(audience);
    let begun = [1, 1, 2, 2].map(|expected| {
        encoders.encode(&()).unwrap();
        (BEGUN.load(Relaxed), expected)
    });
    assert!(begun.iter().all(|(begun, expected)| begun == expected));
    assert_eq!(encoders.encode(&()), Err("it cannot".to_owned()));
}

/// It does not begin in the larger size.
struct Small(Done);

impl Encode for Small {
    type Picture = ();

    fn start(size: Size, _: u32, done: Done) -> Result<Self, String> {
        match size == Size::ALL[0] {
            true => Ok(Self(done)),
            false => Err("too large".to_owned()),
        }
    }

    fn set_rate(&mut self, _: u32) -> Result<(), String> {
        Ok(())
    }

    fn encode(&mut self, (): &(), whole: bool) -> Result<(), String> {
        (self.0)(Encoded {
            whole,
            bytes: vec![1],
        });
        Ok(())
    }
}

#[tokio::test]
async fn one_device_that_gets_none_does_not_take_them_from_the_others() {
    let (_ends, [to_one, one]) = connected().await;
    let (_others, [to_other, _other]) = connected().await;
    let audience = Arc::<Audience>::default();
    let film = |to, size| Arc::new(Film::new(to, Arc::default(), size));
    let (large, small) = (film(to_other, Size::ALL[1]), film(to_one, Size::ALL[0]));
    audience.set(vec![large.clone(), small.clone()]);
    let mut encoders = Encoders::<Small>::new(audience.clone());
    encoders.encode(&()).unwrap();
    let picture = tokio::time::timeout(Duration::from_secs(5), one.quic().accept_uni());
    picture.await.expect("it is sent").unwrap();
    assert_eq!(encoders.broken.len(), 1);

    // in another size it begins anew
    large.set_size(Size::ALL[0]);
    encoders.encode(&()).unwrap();
    assert_eq!(encoders.broken.len(), 0);
    // or after a while
    large.set_size(Size::ALL[1]);
    encoders.encode(&()).unwrap();
    let before = Instant::now();
    encoders.broken[0].2 -= RETRY;
    while encoders.broken.first().is_none_or(|known| known.2 < before) {
        encoders.encode(&()).unwrap();
        sleep(Duration::from_millis(5)).await;
    }
    // nobody else is left
    audience.set(vec![large]);
    while encoders.encode(&()).is_ok() {
        sleep(Duration::from_millis(5)).await;
    }
    audience.set(Vec::new());
    encoders.encode(&()).unwrap();
}
