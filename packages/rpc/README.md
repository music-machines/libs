# @mm/rpc

A typed client for [`mm-rpc`](../../crates/mm-rpc/README.md) servers. You supply
three types: the requests (a union with a `method` and optional `params`), the
replies and the events. They can be generated from the server's Rust types.

`RpcClient` works over any `Transport` that sends and receives lines:

```ts
import { RpcClient, type Transport } from "@mm/rpc";

type Request = { method: "add"; params: { amount: number } };
type Response = { total: number };
type Event = { revision: number };

export async function addFive(transport: Transport): Promise<number> {
  const client = new RpcClient<Request, Response, Event>(transport);
  client.onEvent((event) => console.log("changed", event.revision));
  const reply = await client.call("add", { amount: 5 });
  return reply.total;
}
```

A failed request rejects with `RpcError`. Call `closeAll` when the connection
ends: waiting requests and any made later reject, so none hang.

`@mm/rpc/node` is for Node only, such as Electron's main process.
`startSidecar(binary, args, onLine, onExit)` runs a server as a child process and
talks to it over standard input and output. Don't import it into browser code.

The package ships as TypeScript source.
