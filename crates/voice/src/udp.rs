//! Descubrimiento de la dirección UDP externa. La app gestiona el socket.

use std::net::IpAddr;

#[derive(Clone, Copy)]
pub(crate) enum Discovery {
    Public,
    #[cfg(any(
        test,
        feature = "test-server-release",
        all(feature = "test-server", debug_assertions)
    ))]
    FakeServer,
}

impl Discovery {
    /// No enviar sondas a puertos de servicios privilegiados.
    pub(crate) fn destination(self, ip: IpAddr, port: u16) -> Option<IpAddr> {
        self.address(ip, port).filter(|_| port >= 1024)
    }

    /// El NAT puede asignarnos cualquier puerto externo distinto de cero.
    pub(crate) fn address(self, ip: IpAddr, port: u16) -> Option<IpAddr> {
        let ip = ip.to_canonical();
        if port == 0 {
            return None;
        }
        #[cfg(any(
            test,
            feature = "test-server-release",
            all(feature = "test-server", debug_assertions)
        ))]
        if matches!(self, Self::FakeServer) && ip.is_loopback() {
            return Some(ip);
        }
        let routable = match ip {
            IpAddr::V4(v4) => {
                !(v4.is_private()
                    || v4.is_loopback()
                    || v4.is_link_local()
                    || v4.is_documentation()
                    || matches!(
                        v4.octets(),
                        [0 | 224..=255, ..]
                            | [100, 64..=127, ..]
                            | [192, 0, 0, _]
                            | [192, 88, 99, _]
                            | [198, 18..=19, ..]
                    ))
            }
            IpAddr::V6(v6) => {
                // Solo unicast global 2000::/3, excluyendo asignaciones
                // especiales IETF (incluido Teredo), documentación y 6to4.
                let [a, b, ..] = v6.segments();
                (0x2000..=0x3fff).contains(&a)
                    && !matches!(
                        (a, b),
                        (0x2001, 0..=0x01ff | 0x0db8) | (0x2002, _) | (0x3fff, 0..=0x0fff)
                    )
            }
        };
        routable.then_some(ip)
    }
}

pub fn ip_discovery_request(ssrc: u32) -> [u8; 74] {
    let mut request = [0; 74];
    request[..4].copy_from_slice(&[0, 1, 0, 70]);
    request[4..8].copy_from_slice(&ssrc.to_be_bytes());
    request
}

/// La respuesta tiene tipo 2 y anuncia 70 bytes tras los campos tipo y longitud.
pub fn parse_ip_discovery(packet: &[u8]) -> Option<(IpAddr, u16)> {
    parse_reply(packet, Discovery::Public)
}

pub(crate) fn parse_reply(packet: &[u8], policy: Discovery) -> Option<(IpAddr, u16)> {
    if packet.len() != 74 || packet[..4] != [0, 2, 0, 70] {
        return None;
    }
    let address = &packet[8..72];
    let end = address.iter().position(|&b| b == 0)?;
    let ip = str::from_utf8(&address[..end]).ok()?.parse().ok()?;
    let port = u16::from_be_bytes([packet[72], packet[73]]);
    Some((policy.address(ip, port)?, port))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fake_server_only_allows_loopback_with_explicit_opt_in() {
        let mut reply = ip_discovery_request(1);
        reply[1] = 2;
        reply[8..17].copy_from_slice(b"127.0.0.1");
        reply[72..].copy_from_slice(&5000u16.to_be_bytes());
        assert_eq!(parse_ip_discovery(&reply), None);
        assert_eq!(
            parse_reply(&reply, Discovery::FakeServer),
            Some(("127.0.0.1".parse().unwrap(), 5000))
        );
        assert!(
            Discovery::FakeServer
                .address("10.1.2.3".parse().unwrap(), 5000)
                .is_none()
        );
    }

    #[test]
    fn discovery_rejects_internal_and_reserved_addresses() {
        for address in [
            "127.0.0.1",
            "::ffff:192.168.0.7",
            "2001:db8::1",
            "ff02::1",
            "0.0.0.0",
        ] {
            let mut reply = ip_discovery_request(1);
            reply[1] = 2;
            reply[8..8 + address.len()].copy_from_slice(address.as_bytes());
            reply[72..].copy_from_slice(&5000u16.to_be_bytes());
            assert_eq!(parse_ip_discovery(&reply), None, "{address}");
        }
    }

    #[test]
    fn ip_discovery_roundtrip() {
        let request = ip_discovery_request(0x1234_5678);
        assert_eq!(&request[..8], &[0, 1, 0, 70, 0x12, 0x34, 0x56, 0x78]);
        assert_eq!(&request[8..], &[0; 66]);
        assert_eq!(parse_ip_discovery(&request), None);

        for address in ["8.8.8.8", "2606:4700:4700::1111"] {
            let mut reply = request;
            reply[1] = 2;
            reply[8..8 + address.len()].copy_from_slice(address.as_bytes());
            reply[72..].copy_from_slice(&[0x13, 0x88]);
            assert_eq!(
                parse_ip_discovery(&reply),
                Some((address.parse().unwrap(), 5000))
            );
            for len in 0..74 {
                assert_eq!(parse_ip_discovery(&reply[..len]), None);
            }
            assert_eq!(parse_ip_discovery(&[reply.as_slice(), &[0]].concat()), None);
            for (index, value) in [(0, 1), (1, 3), (2, 1), (3, 69), (8, 0), (8, 255), (8, b'x')] {
                let mut bad = reply;
                bad[index] = value;
                assert_eq!(parse_ip_discovery(&bad), None);
            }
            reply[72..].fill(0);
            assert_eq!(parse_ip_discovery(&reply), None);
        }
    }
}
