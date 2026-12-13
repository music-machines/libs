import { expect, it } from "vitest";
import { RpcClient, RpcError } from "./index";

type Req = { method: "add"; params: { amount: number } } | { method: "get" };
type Ev = { type: "changed" };

function setup() {
  const sent: any[] = [];
  let deliver: (l: string) => void = () => {};
  const client = new RpcClient<Req, number, Ev>({
    send: (l) => sent.push(JSON.parse(l)),
    onLine: (cb) => (deliver = cb),
  });
  return { client, sent, reply: (v: unknown) => deliver(JSON.stringify(v)) };
}

it("matches replies by id, sends params only when given, and surfaces errors", async () => {
  const { client, sent, reply } = setup();
  const a = client.call("add", { amount: 2 });
  const b = client.call("get").catch((e) => e);
  expect(sent[0].params).toEqual({ amount: 2 });
  expect("params" in sent[1]).toBe(false);
  reply({ id: 2, error: { code: -32000, message: "no", data: { n: 1 } } });
  reply({ id: 1, result: 5 });
  expect(await a).toBe(5);
  const err = await b;
  expect(err).toBeInstanceOf(RpcError);
  expect([err.code, err.message, err.data]).toEqual([-32000, "no", { n: 1 }]);
});

it("delivers events until unsubscribed and fails pending calls when closed", async () => {
  const { client, reply } = setup();
  const seen: Ev[] = [];
  const off = client.onEvent((e) => seen.push(e));
  reply({ method: "event", params: { type: "changed" } });
  off();
  reply({ method: "event", params: { type: "changed" } });
  expect(seen).toHaveLength(1);
  const p = client.call("get");
  client.closeAll("server exited");
  await expect(p).rejects.toThrow("server exited");
});

it("fails a call made after closing instead of waiting for ever", async () => {
  const { client } = setup();
  client.closeAll("server exited");
  await expect(client.call("get")).rejects.toThrow("server exited");
});

// Compile-time checks: wrong and missing params must not type-check.
// @ts-expect-error wrong field type
void ((c: RpcClient<Req, number, Ev>) => c.call("add", { amount: "x" }));
// @ts-expect-error params are required
void ((c: RpcClient<Req, number, Ev>) => c.call("add"));
// @ts-expect-error unknown method
void ((c: RpcClient<Req, number, Ev>) => c.call("nope"));
