//! DNS workers scoped to a single outbound attempt, including TCP fallback.

use std::{
    future::Future,
    io,
    net::SocketAddr,
    pin::Pin,
    sync::{Arc, Mutex, PoisonError, Weak},
    time::Duration,
};

use hickory_resolver::{
    Hosts, Resolver,
    config::{LookupIpStrategy, ResolveHosts, ResolverConfig, ResolverOpts},
    lookup_ip::LookupIp,
    net::{
        NetError,
        runtime::{RuntimeProvider, Spawn, TokioRuntimeProvider},
    },
};
use tokio::task::JoinSet;

pub(super) struct Dns {
    config: ResolverConfig,
    options: ResolverOpts,
    hosts: Arc<Hosts>,
}

impl Dns {
    pub(super) fn from_system() -> Result<Self, NetError> {
        let (config, options) = hickory_resolver::system_conf::read_system_conf()?;
        Ok(Self::new(config, options))
    }

    pub(super) fn new(config: ResolverConfig, mut options: ResolverOpts) -> Self {
        let hosts = Arc::new(match options.use_hosts_file {
            ResolveHosts::Auto | ResolveHosts::Always => Hosts::from_system().unwrap_or_default(),
            ResolveHosts::Never => Hosts::default(),
        });
        // Load the hosts file once at application startup, outside the async lookup.
        options.use_hosts_file = ResolveHosts::Never;
        options.ip_strategy = LookupIpStrategy::Ipv4AndIpv6;
        options.attempts = 1;
        Self {
            config,
            options,
            hosts,
        }
    }

    pub(super) async fn lookup(&self, hostname: &str) -> Result<LookupIp, NetError> {
        // The lookup alone owns the task set. Dropping it aborts and drops TCP workers,
        // even when Hickory is parked waiting for its own timeout or the next DNS packet.
        let tasks = Arc::new(Mutex::new(JoinSet::new()));
        let runtime = LookupRuntime {
            tasks: Arc::downgrade(&tasks),
            io: TokioRuntimeProvider::default(),
        };
        let mut resolver = Resolver::builder_with_config(self.config.clone(), runtime)
            .with_options(self.options.clone())
            .build()?;
        resolver.set_hosts(Arc::clone(&self.hosts));
        let result = resolver.lookup_ip(format!("{hostname}.")).await;
        drop(tasks);
        result
    }
}

#[derive(Clone)]
struct LookupRuntime {
    tasks: Weak<Mutex<JoinSet<()>>>,
    io: TokioRuntimeProvider,
}

impl Spawn for LookupRuntime {
    fn spawn_bg(&mut self, task: impl Future<Output = ()> + Send + 'static) {
        if let Some(tasks) = self.tasks.upgrade() {
            let mut tasks = tasks.lock().unwrap_or_else(PoisonError::into_inner);
            while let Some(result) = tasks.try_join_next() {
                if result.is_err_and(|error| error.is_panic()) {
                    tracing::warn!("outbound DNS worker exited unexpectedly");
                }
            }
            tasks.spawn(task);
        }
    }
}

impl RuntimeProvider for LookupRuntime {
    type Handle = Self;
    type Timer = <TokioRuntimeProvider as RuntimeProvider>::Timer;
    type Udp = <TokioRuntimeProvider as RuntimeProvider>::Udp;
    type Tcp = <TokioRuntimeProvider as RuntimeProvider>::Tcp;

    fn create_handle(&self) -> Self::Handle {
        self.clone()
    }

    fn connect_tcp(
        &self,
        server: SocketAddr,
        bind: Option<SocketAddr>,
        timeout: Option<Duration>,
    ) -> Pin<Box<dyn Future<Output = io::Result<Self::Tcp>> + Send>> {
        self.io.connect_tcp(server, bind, timeout)
    }

    fn bind_udp(
        &self,
        local: SocketAddr,
        server: SocketAddr,
    ) -> Pin<Box<dyn Future<Output = io::Result<Self::Udp>> + Send>> {
        self.io.bind_udp(local, server)
    }
}
