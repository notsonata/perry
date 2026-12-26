use super::*;
use std::net::{IpAddr, Ipv4Addr};

const ADDR: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);

#[test]
fn only_a_single_peer_is_the_one_that_holds_the_button() {
    let files = Files::new(Default::default());
    let [first, second] = [1, 2].map(|port| SocketAddr::new(ADDR, port));
    assert_eq!(files.holder(), None);
    files.set_holder(first, Some("a".to_owned()));
    files.set_holder(first, Some("a".to_owned()));
    assert_eq!(files.holder().as_deref(), Some("a"));
    files.set_holder(second, Some("b".to_owned()));
    assert_eq!(files.holder(), None);
    files.set_holder(first, None);
    assert_eq!(files.holder().as_deref(), Some("b"));
}
