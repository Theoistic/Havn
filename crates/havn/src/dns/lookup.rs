//! Whether a record can be seen yet: asks the zone's own name servers for
//! it, not a resolver that may remember an older answer. An authority asks
//! them too, and one that looks too early refuses the name.

use std::net::{IpAddr, SocketAddr};
use std::time::{Duration, Instant};

use havn_engine::tls::TxtRecord;
use hickory_resolver::TokioResolver;
use hickory_resolver::config::{NameServerConfig, ResolverConfig, ResolverOpts};
use hickory_resolver::net::runtime::TokioRuntimeProvider;
use hickory_resolver::net::{DnsError, NetError};
use hickory_resolver::proto::rr::{RData, RecordType};

use super::possible_zones;

/// The port every name server answers on.
const PORT: u16 = 53;

/// Finds a zone's name servers and asks them.
#[derive(Debug)]
pub struct NameServers {
    /// Where their names and addresses are asked for; without one, where
    /// this server is set up to ask.
    system: Option<ResolverConfig>,
    port: u16,
    timing: Timing,
}

#[derive(Clone, Copy, Debug)]
pub struct Timing {
    /// How long a record may take to appear.
    pub limit: Duration,
    /// How long to wait before asking again.
    pub pause: Duration,
    /// How long to wait once it is there. The large providers answer from
    /// many places under one address, and this server sees only the
    /// nearest.
    pub settle: Duration,
    /// How long one question may take. It is asked twice.
    pub answer: Duration,
}

const TIMING: Timing = Timing {
    limit: Duration::from_secs(10 * 60),
    pause: Duration::from_secs(5),
    settle: Duration::from_secs(15),
    answer: Duration::from_secs(4),
};

impl NameServers {
    /// As this server is set up.
    pub fn new() -> Self {
        Self {
            system: None,
            port: PORT,
            timing: TIMING,
        }
    }

    /// Waits until every name server of the record's zone that answers has
    /// it, or says why that did not happen.
    pub async fn appears(&self, record: &TxtRecord) -> Result<(), String> {
        let servers = self.of_zone(&record.name).await?;
        appears_at(&servers, record, self.timing).await
    }

    /// The name servers of the zone that the record `name` is in.
    async fn of_zone(&self, name: &str) -> Result<Vec<Server>, String> {
        let system = self.system().map_err(|error| {
            format!("this server's own DNS settings could not be read: {error}")
        })?;
        for zone in possible_zones(name) {
            let names = system
                .lookup(full(zone), RecordType::NS)
                .await
                .map(|found| {
                    // A name that points elsewhere answers with the name
                    // servers of that place.
                    let own = found.answers().iter();
                    own.filter(|record| record.name.to_ascii() == full(zone))
                        .filter_map(|record| match &record.data {
                            RData::NS(server) => Some(server.0.to_ascii()),
                            _ => None,
                        })
                        .collect::<Vec<_>>()
                });
            match names {
                Ok(names) if names.is_empty() => {}
                Ok(names) => return self.found(&system, zone, names).await,
                Err(error) if has_none(&error) => {}
                Err(error) => {
                    return Err(format!(
                        "the name servers of {zone} could not be looked up: {error}"
                    ));
                }
            }
        }
        Err(format!("no zone was found that {name} is in"))
    }

    async fn found(
        &self,
        system: &TokioResolver,
        zone: &str,
        names: Vec<String>,
    ) -> Result<Vec<Server>, String> {
        let mut servers = Vec::new();
        for name in names {
            // One whose address is not found is as good as silent.
            let addresses: Vec<IpAddr> = match system.lookup_ip(name.as_str()).await {
                Ok(found) => found.iter().collect(),
                Err(_) => continue,
            };
            let name = name.trim_end_matches('.');
            servers.push(Server::at(name, &addresses, self.port, self.timing.answer)?);
        }
        if servers.is_empty() {
            return Err(format!(
                "the addresses of the name servers of {zone} could not be looked up"
            ));
        }
        Ok(servers)
    }

    fn system(&self) -> Result<TokioResolver, NetError> {
        let mut builder = match &self.system {
            Some(config) => {
                TokioResolver::builder_with_config(config.clone(), TokioRuntimeProvider::default())
            }
            None => TokioResolver::builder_tokio()?,
        };
        // Nothing is remembered: it may be about to change.
        builder.options_mut().cache_size = 0;
        builder.build()
    }
}

/// One name server, asked directly.
#[derive(Debug)]
pub struct Server {
    name: String,
    resolver: TokioResolver,
}

impl Server {
    /// The one called `name` at these addresses, which gets `answer` to
    /// answer in.
    pub fn at(
        name: &str,
        addresses: &[IpAddr],
        port: u16,
        answer: Duration,
    ) -> Result<Self, String> {
        let at = |address: &IpAddr| {
            let mut server = NameServerConfig::udp_and_tcp(*address);
            for connection in &mut server.connections {
                connection.port = port;
                connection.bind_addr = asked_from(*address);
            }
            server
        };
        let config = ResolverConfig::from_name_servers(addresses.iter().map(at).collect());
        let mut options = ResolverOpts::default();
        options.cache_size = 0;
        options.timeout = answer;
        options.recursion_desired = false;
        let resolver = TokioResolver::builder_with_config(config, TokioRuntimeProvider::default())
            .with_options(options)
            .build()
            .map_err(|error| format!("{name} could not be asked: {error}"))?;
        Ok(Self {
            name: name.to_owned(),
            resolver,
        })
    }

    /// Whether it answers with `record`; `None` when it does not answer.
    async fn has(&self, record: &TxtRecord) -> Option<bool> {
        match self
            .resolver
            .lookup(full(&record.name), RecordType::TXT)
            .await
        {
            Ok(found) => Some(found.answers().iter().any(|answer| match &answer.data {
                RData::TXT(text) => text.txt_data.concat() == record.value.as_bytes(),
                _ => false,
            })),
            Err(error) if has_none(&error) => Some(false),
            Err(_) => None,
        }
    }
}

/// Waits until all of `servers` that answer have `record`. One that is
/// down does not hold it up: an authority passes over it as well.
pub async fn appears_at(
    servers: &[Server],
    record: &TxtRecord,
    timing: Timing,
) -> Result<(), String> {
    let started = Instant::now();
    loop {
        let (mut without, mut silent) = (Vec::new(), Vec::new());
        for server in servers {
            match server.has(record).await {
                Some(true) => {}
                Some(false) => without.push(server.name.as_str()),
                None => silent.push(server.name.as_str()),
            }
        }
        if without.is_empty() && silent.len() < servers.len() {
            tokio::time::sleep(timing.settle).await;
            return Ok(());
        }
        if started.elapsed() + timing.pause >= timing.limit {
            return Err(if without.is_empty() {
                format!(
                    "none of the zone's name servers answers this server ({}). It must be able to ask them on port 53",
                    silent.join(", ")
                )
            } else {
                format!(
                    "the DNS record {} did not appear at {} within {} minutes",
                    record.name,
                    without.join(", "),
                    timing.limit.as_secs() / 60
                )
            });
        }
        tokio::time::sleep(timing.pause).await;
    }
}

/// Where the name server at `address` is asked from, if that matters: one on
/// this computer from there, so that no firewall wonders who else may answer.
fn asked_from(address: IpAddr) -> Option<SocketAddr> {
    address.is_loopback().then(|| (address, 0).into())
}

/// With the dot at the end, no search domain of this server is tried.
fn full(name: &str) -> String {
    format!("{name}.")
}

/// The answer was that there is no such record, or no such name.
fn has_none(error: &NetError) -> bool {
    matches!(error, NetError::Dns(DnsError::NoRecordsFound(_)))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::net::Ipv4Addr;
    use std::sync::{Arc, Mutex};

    use hickory_resolver::proto::op::{Message, ResponseCode};
    use hickory_resolver::proto::rr::rdata::{A, CNAME, NS, TXT};
    use hickory_resolver::proto::rr::{Name, Record};
    use tokio::net::UdpSocket;

    use super::*;

    const NAME: &str = "_acme-challenge.apps.example.com";
    const QUICK: Timing = Timing {
        limit: Duration::from_millis(900),
        pause: Duration::from_millis(50),
        settle: Duration::ZERO,
        answer: Duration::from_millis(150),
    };

    type Records = Arc<Mutex<BTreeMap<String, Vec<RData>>>>;

    fn name(name: &str) -> Name {
        Name::from_ascii(full(name)).unwrap()
    }

    /// A name server at `address` that answers with what is in `records`.
    async fn serve(address: SocketAddr, records: &Records) -> SocketAddr {
        let socket = UdpSocket::bind(address).await.unwrap();
        let address = socket.local_addr().unwrap();
        let records = Arc::clone(records);
        tokio::spawn(async move {
            let mut packet = [0; 4_096];
            while let Ok((length, from)) = socket.recv_from(&mut packet).await {
                let asked = Message::from_vec(&packet[..length]).unwrap();
                let query = asked.queries[0].clone();
                let mut answer = Message::response(asked.metadata.id, asked.metadata.op_code);
                let known = records
                    .lock()
                    .unwrap()
                    .get(&query.name().to_ascii())
                    .cloned();
                match known {
                    Some(known) => {
                        let fits = known.into_iter().filter(|data| {
                            [query.query_type(), RecordType::CNAME].contains(&data.record_type())
                        });
                        answer.add_answers(
                            fits.map(|data| Record::from_rdata(query.name().clone(), 60, data)),
                        );
                    }
                    None => answer.metadata.response_code = ResponseCode::NXDomain,
                }
                answer.add_query(query);
                let _ = socket.send_to(&answer.to_vec().unwrap(), from).await;
            }
        });
        address
    }

    fn put(records: &Records, at: &str, data: RData) {
        let mut records = records.lock().unwrap();
        records.entry(full(at)).or_default().push(data);
    }

    fn text(value: &str) -> RData {
        RData::TXT(TXT::try_new([value.as_bytes()].into_iter()).unwrap())
    }

    fn proof() -> TxtRecord {
        TxtRecord {
            name: NAME.to_owned(),
            value: "digest".to_owned(),
        }
    }

    /// The zone example.com with two name servers, and what each answers.
    /// The first also answers for the whole DNS.
    async fn zone() -> (NameServers, Records, Records) {
        let (first, second) = (Records::default(), Records::default());
        let address = serve((Ipv4Addr::LOCALHOST, 0).into(), &first).await;
        let other = Ipv4Addr::new(127, 0, 0, 2);
        serve((other, address.port()).into(), &second).await;
        for (server, at) in [("ns1", Ipv4Addr::LOCALHOST), ("ns2", other)] {
            let server = format!("{server}.example.com");
            put(&first, "example.com", RData::NS(NS(name(&server))));
            put(&first, &server, RData::A(A(at)));
        }
        let mut system = NameServerConfig::udp(address.ip());
        system.connections[0].port = address.port();
        system.connections[0].bind_addr = asked_from(address.ip());
        let servers = NameServers {
            system: Some(ResolverConfig::from_name_servers(vec![system])),
            port: address.port(),
            timing: QUICK,
        };
        (servers, first, second)
    }

    #[tokio::test]
    async fn a_record_is_there_once_every_name_server_of_the_zone_has_it() {
        let (servers, first, second) = zone().await;
        put(&first, NAME, text("someone else's"));
        put(&first, NAME, text("digest"));
        assert_eq!(
            servers.appears(&proof()).await,
            Err(format!(
                "the DNS record {NAME} did not appear at ns2.example.com within 0 minutes"
            ))
        );

        // The second gets it while Havn waits.
        let late = Arc::clone(&second);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(200)).await;
            put(&late, NAME, text("digest"));
        });
        assert_eq!(servers.appears(&proof()).await, Ok(()));
    }

    #[tokio::test]
    async fn a_name_server_that_is_down_does_not_hold_it_up() {
        let (servers, first, second) = zone().await;
        put(
            &first,
            "example.com",
            RData::NS(NS(name("ns3.example.com"))),
        );
        put(&first, "ns3.example.com", RData::A(A::new(127, 0, 0, 3)));
        put(&first, NAME, text("digest"));
        put(&second, NAME, text("digest"));
        assert_eq!(servers.appears(&proof()).await, Ok(()));
    }

    #[tokio::test]
    async fn name_servers_that_never_answer_are_named() {
        let (mut servers, _, _) = zone().await;
        // Nobody is there: the zone's servers are asked on another port
        // than the one that says where they are.
        let unused = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        servers.port = unused.local_addr().unwrap().port();
        let reason = servers.appears(&proof()).await.unwrap_err();
        assert_eq!(
            reason,
            "none of the zone's name servers answers this server (ns1.example.com, ns2.example.com). It must be able to ask them on port 53"
        );
    }

    #[tokio::test]
    async fn the_closest_zone_is_the_one_asked_and_a_name_that_points_elsewhere_is_none() {
        let (servers, first, second) = zone().await;
        put(
            &first,
            "elsewhere.net",
            RData::NS(NS(name("ns.elsewhere.net"))),
        );
        put(
            &first,
            "apps.example.com",
            RData::CNAME(CNAME(name("elsewhere.net"))),
        );
        put(&first, NAME, text("digest"));
        put(&second, NAME, text("digest"));
        assert_eq!(servers.appears(&proof()).await, Ok(()));

        // Handed on to name servers of its own that cannot be found.
        first.lock().unwrap().remove("apps.example.com.");
        put(
            &first,
            "apps.example.com",
            RData::NS(NS(name("ns.gone.example"))),
        );
        assert_eq!(
            servers.appears(&proof()).await,
            Err(
                "the addresses of the name servers of apps.example.com could not be looked up"
                    .to_owned()
            )
        );
    }

    #[tokio::test]
    async fn a_name_in_no_zone_is_said_so() {
        let (servers, _, _) = zone().await;
        let record = TxtRecord {
            name: "_acme-challenge.nowhere.invalid-zone.org".to_owned(),
            value: "digest".to_owned(),
        };
        assert_eq!(
            servers.appears(&record).await,
            Err(format!("no zone was found that {} is in", record.name))
        );
    }
}
