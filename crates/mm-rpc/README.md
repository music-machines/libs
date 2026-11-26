# mm-rpc

A JSON-RPC 2.0 server with one message per line, so an audio engine can run apart
from its UI. Implement `Service`, then serve it with `serve_stdio`,
`serve_stream` or, on Unix, `serve_unix`. The TypeScript client is
[`@mm/rpc`](../../packages/rpc/README.md).

One thread owns the service and handles requests in order, so the service doesn't
need to be `Send`. A long request delays all other requests and events. Clients
receive the "changed" event when `revision` moves, and whatever `poll_events`
returns about 30 times a second.

```rust,no_run
use mm_rpc::{serve_stdio, RpcError, Service};
use serde::{Deserialize, Serialize};

#[derive(Deserialize)]
#[serde(tag = "method", content = "params", rename_all = "snake_case")]
enum Request {
    Add { amount: i64 },
}

#[derive(Serialize)]
struct Total {
    total: i64,
}

#[derive(Serialize)]
struct Changed {
    revision: u64,
}

#[derive(Default)]
struct Counter {
    total: i64,
    revision: u64,
}

impl Service for Counter {
    type Request = Request;
    type Response = Total;
    type Event = Changed;

    fn handle(&mut self, request: Request) -> Result<Total, RpcError> {
        let Request::Add { amount } = request;
        self.total = self
            .total
            .checked_add(amount)
            .ok_or_else(|| RpcError::failed("the total is too large"))?;
        self.revision += 1;
        Ok(Total { total: self.total })
    }

    fn revision(&self) -> u64 {
        self.revision
    }

    fn changed(&self, revision: u64) -> Changed {
        Changed { revision }
    }

    fn poll_events(&mut self, _dt_secs: f32) -> Vec<Changed> {
        Vec::new()
    }
}

fn main() {
    // Standard output carries the protocol, so send logs to standard error.
    serve_stdio(Counter::default());
}
```

The method name `shutdown` is reserved and stops the server.

**There is no authentication.** Any client that can reach the stream or socket
can call every method, including `shutdown`. With `serve_unix`, access depends
on filesystem permissions, which the library doesn't set. Choose a private
directory for the socket; `default_socket` falls back to the shared temporary
directory when `XDG_RUNTIME_DIR` isn't set. Don't expose the protocol to a
network.
