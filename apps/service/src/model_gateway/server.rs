use super::{GatewayError, PreparedGateway, RunningGateway, Shared, cancelled, http};
use axum::{Router as HttpRouter, routing::post};
use hyper_util::{
    rt::{TokioExecutor, TokioIo, TokioTimer},
    server::conn::auto::Builder,
    service::TowerToHyperService,
};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};
use tokio::sync::{Semaphore, watch};
use tokio::{net::TcpListener, task::JoinSet};

impl PreparedGateway {
    /// Binds one new private loopback listener. Existing terminals/configurations are untouched.
    ///
    /// # Errors
    /// Returns a fixed error if loopback binding or state initialization fails.
    pub async fn start(self) -> Result<RunningGateway, GatewayError> {
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .map_err(|_| GatewayError::Unavailable)?;
        let address = listener
            .local_addr()
            .map_err(|_| GatewayError::Unavailable)?;
        let (stopped, _) = watch::channel(false);
        let shared = Arc::new(Shared {
            requests: Arc::new(Semaphore::new(self.limits.requests)),
            connections: Arc::new(Semaphore::new(self.limits.connections)),
            routing: self.routing,
            endpoints: self.endpoints,
            client: self.client,
            limits: self.limits,
            host: address.to_string(),
            grants: Mutex::new(HashMap::new()),
            stopped,
        });
        let router = HttpRouter::new()
            .route("/v1/responses", post(http::responses))
            .route("/v1/messages", post(http::messages))
            .with_state(shared.clone());
        let owner = shared.clone();
        let task = tokio::spawn(async move {
            let mut connections = JoinSet::new();
            let mut stop = owner.stopped.subscribe();
            loop {
                tokio::select! {
                    biased;
                    () = cancelled(&mut stop) => break,
                    _ = connections.join_next(), if !connections.is_empty() => {},
                    accepted = listener.accept() => {
                        let Ok((stream, peer)) = accepted else { break; };
                        if !peer.ip().is_loopback() { continue; }
                        let Ok(permit) = owner.connections.clone().try_acquire_owned() else { continue; };
                        let router = router.clone(); let mut stop = owner.stopped.subscribe();
                        let header_timeout = owner.limits.header_timeout;
                        connections.spawn(async move {
                            let _permit = permit;
                            let mut builder = Builder::new(TokioExecutor::new()).http1_only();
                            builder.http1().max_buf_size(16*1024).max_headers(32)
                                .timer(TokioTimer::new()).header_read_timeout(header_timeout);
                            let io = TokioIo::new(stream);
                            let service = TowerToHyperService::new(router);
                            let connection = builder.serve_connection(io, service);
                            tokio::pin!(connection);
                            tokio::select! {
                                () = cancelled(&mut stop) => {},
                                _ = &mut connection => {},
                            }
                        });
                    }
                }
            }
            owner.stop();
            connections.abort_all();
            while connections.join_next().await.is_some() {}
        });
        Ok(RunningGateway {
            shared,
            address,
            task: Some(task),
        })
    }
}
