/**
 * A line-oriented channel to an `mm-rpc` server. In Electron the preload script
 * provides one backed by IPC; tests can supply their own.
 */
export interface Transport {
  send(line: string): void;
  /** Called once per received line. */
  onLine(cb: (line: string) => void): void;
}

/** The protocol's request union, as generated from the server's types. */
export interface RequestShape {
  method: string;
}

export type ParamsOf<Req extends RequestShape, M extends Req["method"]> =
  Extract<Req, { method: M }> extends { params: infer P } ? P : never;

export class RpcError extends Error {
  constructor(
    readonly code: number,
    message: string,
    readonly data?: unknown,
  ) {
    super(message);
    this.name = "RpcError";
  }
}

type Pending<Res> = { resolve: (r: Res) => void; reject: (e: Error) => void };

/** Typed JSON-RPC client: matches replies by id and delivers pushed events. */
export class RpcClient<Req extends RequestShape, Res, Ev> {
  private nextId = 1;
  private pending = new Map<number, Pending<Res>>();
  private listeners = new Set<(e: Ev) => void>();
  /** Why the server is gone, once it is. */
  private closed: string | null = null;

  constructor(private transport: Transport) {
    transport.onLine((line) => this.receive(line));
  }

  private receive(line: string) {
    if (!line.trim()) return;
    const msg = JSON.parse(line);
    if (msg.method === "event") {
      for (const l of this.listeners) l(msg.params as Ev);
      return;
    }
    const p = this.pending.get(msg.id);
    if (!p) return;
    this.pending.delete(msg.id);
    if (msg.error) p.reject(new RpcError(msg.error.code, msg.error.message, msg.error.data));
    else p.resolve(msg.result as Res);
  }

  /** Subscribe to pushed events. Returns an unsubscribe function. */
  onEvent(cb: (e: Ev) => void): () => void {
    this.listeners.add(cb);
    return () => this.listeners.delete(cb);
  }

  /**
   * Fail every request still waiting, and every later one, e.g. when the server
   * process dies. A restarted server needs a new client.
   */
  closeAll(reason: string) {
    this.closed = reason;
    for (const p of this.pending.values()) p.reject(new Error(reason));
    this.pending.clear();
  }

  call<M extends Req["method"]>(
    method: M,
    ...params: [ParamsOf<Req, M>] extends [never] ? [] : [ParamsOf<Req, M>]
  ): Promise<Res> {
    // Nothing would answer, so waiting would never end.
    if (this.closed !== null) return Promise.reject(new Error(this.closed));
    const id = this.nextId++;
    return new Promise((resolve, reject) => {
      this.pending.set(id, { resolve, reject });
      const body: Record<string, unknown> = { jsonrpc: "2.0", id, method };
      if (params.length) body.params = params[0];
      this.transport.send(JSON.stringify(body));
    });
  }
}
