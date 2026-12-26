/** Node only (Electron's main process): run a server as a child over stdio. */
import { spawn, type ChildProcess } from "node:child_process";
import { StringDecoder } from "node:string_decoder";
import { LineSplitter } from "./lines";

export interface SidecarHandle {
  send(line: string): void;
  stop(): void;
}

/**
 * Run `bin args`, forwarding each stdout line and reporting exit once. The
 * child writes its stderr where this process does, unless `onStderr` is given:
 * then each piece of it goes there instead, to be passed on or kept.
 */
export function startSidecar(
  bin: string,
  args: string[],
  onLine: (line: string) => void,
  onExit: (code: number | null, error?: string) => void,
  onStderr?: (text: string) => void,
): SidecarHandle {
  const child: ChildProcess = spawn(bin, args, { stdio: ["pipe", "pipe", onStderr ? "pipe" : "inherit"] });
  if (onStderr) {
    const stderr = new StringDecoder("utf8");
    child.stderr!.on("data", (d: Buffer) => onStderr(stderr.write(d)));
  }
  let exited = false;
  const exit = (code: number | null, error?: string) => {
    if (exited) return;
    exited = true;
    onExit(code, error);
  };
  const lines = new LineSplitter();
  // Holds back the bytes of a character split across two chunks.
  const utf8 = new StringDecoder("utf8");
  child.stdout!.on("data", (d: Buffer) => lines.push(utf8.write(d)).forEach(onLine));
  // Writing to a child that has died raises EPIPE here; `exit` reports it.
  child.stdin!.on("error", () => {});
  child.on("error", (e) => exit(null, `cannot start ${bin}: ${e.message}`));
  child.on("exit", (code) => exit(code));
  return {
    send: (line) => child.stdin!.write(line + "\n"),
    stop: () => {
      child.stdin!.end(); // a stdio server exits on EOF
      setTimeout(() => child.kill(), 2000).unref();
    },
  };
}
