import { expect, it } from "vitest";
import { startSidecar } from "./node";

/** Run a Node one-liner as the sidecar and collect what comes back. */
function run(script: string, send: string[] = []) {
  return new Promise<{ lines: string[]; code: number | null; error?: string }>((done) => {
    const lines: string[] = [];
    const h = startSidecar(process.execPath, ["-e", script], (l) => lines.push(l), (code, error) =>
      done({ lines, code, error }),
    );
    for (const s of send) h.send(s);
    if (send.length) h.stop();
  });
}

it("exchanges lines and exits on end of input", async () => {
  const r = await run("process.stdin.pipe(process.stdout)", ["one", "two"]);
  expect(r).toEqual({ lines: ["one", "two"], code: 0, error: undefined });
});

it("keeps a character that is split across two chunks", async () => {
  const r = await run(
    "const b = Buffer.from('é\\n'); process.stdout.write(b.subarray(0, 1)); setTimeout(() => process.stdout.write(b.subarray(1)), 50)",
  );
  expect(r.lines).toEqual(["é"]);
});

it("reports a program that cannot start, once", async () => {
  let calls = 0;
  const error = await new Promise<string | undefined>((done) => {
    startSidecar("/no/such/program", [], () => {}, (_c, e) => {
      calls++;
      setTimeout(() => done(e), 100);
    });
  });
  expect(error).toContain("cannot start /no/such/program");
  expect(calls).toBe(1);
});

it("hands over what the child writes to stderr when asked", async () => {
  let heard = "";
  await new Promise<void>((done) => {
    startSidecar(process.execPath, ["-e", "process.stderr.write('oh no\\n')"], () => {}, () => setTimeout(done, 100), (t) => (heard += t));
  });
  expect(heard).toBe("oh no\n");
});
