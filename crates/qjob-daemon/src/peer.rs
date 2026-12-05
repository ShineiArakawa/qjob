//! Which local user is at the other end of a TCP connection.
//!
//! A token only proves that the caller knows it. For a connection that starts on this host the
//! kernel knows more: asked for the socket at the client's end (over `NETLINK_SOCK_DIAG`, as
//! `ss` and `identd` ask), it names the user who owns that socket. The daemon compares that
//! user with the token's, so a token taken from someone else is of no use to another local
//! user.
//!
//! The kernel is asked for exactly one connection. `/proc/net/tcp` would not do: while sockets
//! come and go, reading it can list a socket twice or leave one out.

use std::io;
use std::net::{IpAddr, SocketAddr};
use std::os::fd::AsRawFd;

use nix::errno::Errno;
use nix::sys::socket::{
    AddressFamily, MsgFlags, NetlinkAddr, SockFlag, SockProtocol, SockType, recv, sendto, socket,
};

/// State of a connection that is open in both directions (`TCP_ESTABLISHED`).
const ESTABLISHED: u8 = 1;
/// State of a connection whose server has closed its side (`TCP_CLOSE_WAIT`); the client's
/// socket is still held by its process.
const CLOSE_WAIT: u8 = 8;

const NLMSG_ERROR: u16 = 2;
const SOCK_DIAG_BY_FAMILY: u16 = 20;
const NLM_F_REQUEST: u16 = 1;
const AF_INET: u8 = 2;
const AF_INET6: u8 = 10;
const IPPROTO_TCP: u8 = 6;

/// `nlmsghdr`: length, type, flags, sequence number, port.
const HEADER_LEN: usize = 16;
/// `inet_diag_req_v2`: family, protocol, two unused bytes, states, then the socket's identity.
const REQUEST_LEN: usize = HEADER_LEN + 8 + ID_LEN;
/// `inet_diag_sockid`: both ports, both addresses (16 bytes each), interface, cookie.
const ID_LEN: usize = 48;
/// `inet_diag_msg`: family, state, timer, retransmits, the identity, three counters, uid, inode.
const ANSWER_LEN: usize = HEADER_LEN + 4 + ID_LEN + 20;
/// Where the answer holds the state and the uid.
const STATE_AT: usize = HEADER_LEN + 1;
const UID_AT: usize = HEADER_LEN + 4 + ID_LEN + 12;

/// What the kernel says about the client's end of a connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Owner {
    /// The client's socket is on this host and belongs to this uid.
    Local(u32),
    /// No such socket on this host: the client is elsewhere.
    Absent,
    /// The kernel cannot be trusted to name the owner; the reason is for the log.
    Unclear(&'static str),
}

/// Looks up the owner of the socket at the client's end of the connection from `client` to
/// `server`, the address the client reached the daemon at. Blocking, but only briefly: the
/// kernel answers at once.
///
/// # Errors
///
/// Fails when the kernel cannot be asked.
pub fn owner(client: SocketAddr, server: SocketAddr) -> io::Result<Owner> {
    let Some(request) = request(client, server) else {
        return Ok(Owner::Unclear(
            "the two ends are of different address families",
        ));
    };
    let netlink = socket(
        AddressFamily::Netlink,
        SockType::Raw,
        SockFlag::SOCK_CLOEXEC,
        SockProtocol::NetlinkSockDiag,
    )?;
    sendto(
        netlink.as_raw_fd(),
        &request,
        &NetlinkAddr::new(0, 0),
        MsgFlags::empty(),
    )?;
    // The kernel has queued its answer before `sendto` returned.
    let mut answer = [0_u8; 512];
    let length = recv(netlink.as_raw_fd(), &mut answer, MsgFlags::MSG_DONTWAIT)?;
    read_answer(&answer[..length])
}

/// Checks that the kernel answers at all, by asking for a connection that cannot exist.
///
/// # Errors
///
/// Fails when the kernel cannot be asked, e.g. without its `inet_diag` module.
pub fn probe() -> io::Result<()> {
    // Addresses reserved for documentation (RFC 5737).
    let nowhere = |last| SocketAddr::from(([192, 0, 2, last], 1));
    owner(nowhere(1), nowhere(2)).map(drop)
}

/// The request for the one socket whose local end is `client` and whose remote end is `server`;
/// `None` when the two are not of one address family.
///
/// An IPv4-mapped IPv6 address is asked for as the IPv4 address it is: the kernel finds the
/// socket by its addresses, whichever family it was created in.
fn request(client: SocketAddr, server: SocketAddr) -> Option<[u8; REQUEST_LEN]> {
    let family = match (client.ip().to_canonical(), server.ip().to_canonical()) {
        (IpAddr::V4(_), IpAddr::V4(_)) => AF_INET,
        (IpAddr::V6(_), IpAddr::V6(_)) => AF_INET6,
        _ => return None,
    };
    let mut message = [0_u8; REQUEST_LEN];
    let mut put = |at: usize, bytes: &[u8]| message[at..at + bytes.len()].copy_from_slice(bytes);
    put(0, &u32::try_from(REQUEST_LEN).ok()?.to_ne_bytes());
    put(4, &SOCK_DIAG_BY_FAMILY.to_ne_bytes());
    put(6, &NLM_F_REQUEST.to_ne_bytes());
    put(HEADER_LEN, &[family, IPPROTO_TCP]);
    let id = HEADER_LEN + 8;
    put(id, &client.port().to_be_bytes());
    put(id + 2, &server.port().to_be_bytes());
    put(id + 4, &octets(client.ip()));
    put(id + 20, &octets(server.ip()));
    // No interface, and no cookie to compare (`INET_DIAG_NOCOOKIE`).
    put(id + 40, &[0xff; 8]);
    Some(message)
}

/// The address in network order, IPv4 in the first four of the sixteen bytes.
fn octets(ip: IpAddr) -> [u8; 16] {
    match ip.to_canonical() {
        IpAddr::V4(v4) => {
            let mut bytes = [0_u8; 16];
            bytes[..4].copy_from_slice(&v4.octets());
            bytes
        }
        IpAddr::V6(v6) => v6.octets(),
    }
}

/// Reads the kernel's answer: the socket, or the error that there is none.
///
/// The uid counts only while the socket is open: the kernel reports a socket that its process
/// has closed, or that no process has accepted yet, as root's.
fn read_answer(answer: &[u8]) -> io::Result<Owner> {
    let invalid = || io::Error::new(io::ErrorKind::InvalidData, "unexpected netlink answer");
    let kind = answer.get(4..6).ok_or_else(invalid)?;
    match u16::from_ne_bytes([kind[0], kind[1]]) {
        NLMSG_ERROR => {
            let code = answer
                .get(HEADER_LEN..HEADER_LEN + 4)
                .and_then(|code| code.try_into().ok())
                .map(i32::from_ne_bytes)
                .ok_or_else(invalid)?;
            match Errno::from_raw(code.saturating_neg()) {
                Errno::ENOENT => Ok(Owner::Absent),
                errno => Err(errno.into()),
            }
        }
        SOCK_DIAG_BY_FAMILY if answer.len() >= ANSWER_LEN => {
            let uid = answer[UID_AT..UID_AT + 4]
                .try_into()
                .map_err(|_| invalid())?;
            Ok(match answer[STATE_AT] {
                ESTABLISHED | CLOSE_WAIT => Owner::Local(u32::from_ne_bytes(uid)),
                _ => Owner::Unclear("the client's socket is not open"),
            })
        }
        _ => Err(invalid()),
    }
}

#[cfg(test)]
mod tests {
    use std::net::{TcpListener, TcpStream};

    use super::*;

    fn addr(text: &str) -> SocketAddr {
        text.parse().unwrap()
    }

    #[test]
    fn the_request_names_the_clients_end_first() {
        let message = request(addr("127.0.0.1:54329"), addr("127.0.0.2:8000")).unwrap();
        assert_eq!(message.len(), 72);
        assert_eq!(message[..4], 72_u32.to_ne_bytes());
        assert_eq!(message[4..6], 20_u16.to_ne_bytes());
        assert_eq!(message[6..8], 1_u16.to_ne_bytes());
        assert_eq!(message[8..16], [0; 8]);
        // AF_INET, IPPROTO_TCP.
        assert_eq!(message[16..24], [2, 6, 0, 0, 0, 0, 0, 0]);
        // Ports and addresses in network order.
        assert_eq!(message[24..28], [0xd4, 0x39, 0x1f, 0x40]);
        assert_eq!(message[28..32], [127, 0, 0, 1]);
        assert_eq!(message[32..44], [0; 12]);
        assert_eq!(message[44..48], [127, 0, 0, 2]);
        assert_eq!(message[48..60], [0; 12]);
        assert_eq!(message[60..64], [0; 4]);
        assert_eq!(message[64..72], [0xff; 8]);
    }

    #[test]
    fn mapped_addresses_are_asked_for_as_ipv4() {
        let mapped = request(
            addr("[::ffff:127.0.0.1]:54329"),
            addr("[::ffff:127.0.0.2]:8000"),
        );
        assert_eq!(
            mapped,
            request(addr("127.0.0.1:54329"), addr("127.0.0.2:8000"))
        );
        let v6 = request(addr("[::1]:54329"), addr("[2001:db8::1]:8000")).unwrap();
        assert_eq!(v6[16], 10);
        assert_eq!(v6[28..44], std::net::Ipv6Addr::LOCALHOST.octets());
        assert_eq!(v6[44..46], [0x20, 0x01]);
        assert_eq!(request(addr("127.0.0.1:1"), addr("[::1]:2")), None);
    }

    /// An answer of the kernel for a socket in `state` owned by `uid`.
    fn socket_answer(state: u8, uid: u32) -> Vec<u8> {
        let mut answer = vec![0_u8; ANSWER_LEN];
        answer[..4].copy_from_slice(&u32::try_from(ANSWER_LEN).unwrap().to_ne_bytes());
        answer[4..6].copy_from_slice(&SOCK_DIAG_BY_FAMILY.to_ne_bytes());
        answer[16] = AF_INET;
        answer[17] = state;
        // After the identity come three counters, then the uid and the inode.
        answer[80..84].copy_from_slice(&uid.to_ne_bytes());
        answer
    }

    fn error_answer(errno: i32) -> Vec<u8> {
        let mut answer = vec![0_u8; HEADER_LEN + 4 + HEADER_LEN];
        answer[4..6].copy_from_slice(&NLMSG_ERROR.to_ne_bytes());
        answer[16..20].copy_from_slice(&(-errno).to_ne_bytes());
        answer
    }

    #[test]
    fn an_open_socket_names_its_owner() {
        assert_eq!(
            read_answer(&socket_answer(ESTABLISHED, 1000)).unwrap(),
            Owner::Local(1000)
        );
        assert_eq!(
            read_answer(&socket_answer(CLOSE_WAIT, 1001)).unwrap(),
            Owner::Local(1001)
        );
    }

    /// A socket its process has closed is reported as root's, whoever opened it.
    #[test]
    fn a_socket_that_is_not_open_names_no_owner() {
        // SYN_SENT, SYN_RECV, FIN_WAIT1, FIN_WAIT2, TIME_WAIT, CLOSE, LAST_ACK, LISTEN, CLOSING.
        for state in [2, 3, 4, 5, 6, 7, 9, 10, 11] {
            assert!(
                matches!(
                    read_answer(&socket_answer(state, 0)).unwrap(),
                    Owner::Unclear(_)
                ),
                "{state}"
            );
        }
    }

    #[test]
    fn no_such_socket_is_absent_and_other_errors_are_errors() {
        assert_eq!(
            read_answer(&error_answer(nix::libc::ENOENT)).unwrap(),
            Owner::Absent
        );
        let denied = read_answer(&error_answer(nix::libc::EPERM)).unwrap_err();
        assert_eq!(denied.raw_os_error(), Some(nix::libc::EPERM));
        for junk in [
            &[][..],
            &[0; 5],
            &socket_answer(ESTABLISHED, 1)[..40],
            &[0xee; 100],
        ] {
            assert!(read_answer(junk).is_err(), "{junk:?}");
        }
    }

    fn connected(listen: &str) -> (TcpStream, TcpStream) {
        let listener = TcpListener::bind(listen).unwrap();
        let client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (accepted, _) = listener.accept().unwrap();
        (client, accepted)
    }

    /// The owner of the socket at the other end of `accepted`, as the daemon asks for it.
    fn owner_of_the_peer(accepted: &TcpStream) -> Owner {
        owner(
            accepted.peer_addr().unwrap(),
            accepted.local_addr().unwrap(),
        )
        .unwrap()
    }

    #[test]
    fn the_kernel_names_this_process_as_the_owner_of_its_connections() {
        let me = nix::unistd::geteuid().as_raw();
        for listen in ["127.0.0.1:0", "0.0.0.0:0", "[::1]:0", "[::]:0"] {
            let (_client, accepted) = connected(listen);
            assert_eq!(owner_of_the_peer(&accepted), Owner::Local(me), "{listen}");
        }
    }

    /// An IPv6 socket may connect to an IPv4 listener, and an IPv4 one to a listener on `::`.
    #[test]
    fn sockets_of_the_other_family_are_found() {
        let me = nix::unistd::geteuid().as_raw();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let _client = TcpStream::connect(format!("[::ffff:127.0.0.1]:{port}")).unwrap();
        let (accepted, _) = listener.accept().unwrap();
        assert_eq!(owner_of_the_peer(&accepted), Owner::Local(me));

        let listener = TcpListener::bind("[::]:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let _client = TcpStream::connect(format!("127.0.0.1:{port}")).unwrap();
        let (accepted, _) = listener.accept().unwrap();
        assert!(accepted.peer_addr().unwrap().is_ipv6());
        assert_eq!(owner_of_the_peer(&accepted), Owner::Local(me));
    }

    #[test]
    fn the_kernel_of_this_host_can_be_asked() {
        probe().unwrap();
    }

    #[test]
    fn a_connection_from_elsewhere_has_no_owner_here() {
        let (_client, accepted) = connected("127.0.0.1:0");
        let found = owner(addr("192.0.2.7:40000"), accepted.local_addr().unwrap());
        assert_eq!(found.unwrap(), Owner::Absent);
    }

    /// What a thief would do: send the request and close, so that the socket looks like root's.
    #[test]
    fn a_closed_client_socket_names_no_owner() {
        let (client, accepted) = connected("127.0.0.1:0");
        // Shut down first: a child that another test forks at this moment holds a copy of the
        // descriptor until it calls exec, and closing alone would leave the socket open.
        client.shutdown(std::net::Shutdown::Both).unwrap();
        drop(client);
        let found = owner_of_the_peer(&accepted);
        assert!(
            matches!(found, Owner::Unclear(_) | Owner::Absent),
            "{found:?}"
        );
    }

    /// The table changes all the time; one connection is still answered exactly.
    #[test]
    fn the_answer_is_exact_while_other_sockets_come_and_go() {
        let me = nix::unistd::geteuid().as_raw();
        let (_client, accepted) = connected("127.0.0.1:0");
        let churn = std::thread::spawn(|| {
            for _ in 0..300 {
                drop(connected("127.0.0.1:0"));
            }
        });
        for _ in 0..300 {
            assert_eq!(owner_of_the_peer(&accepted), Owner::Local(me));
        }
        churn.join().unwrap();
    }
}
