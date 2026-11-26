/** Turns arbitrary stdout chunks into whole lines. */
export class LineSplitter {
  private buf = "";

  push(chunk: string | { toString(): string }): string[] {
    this.buf += chunk.toString();
    const parts = this.buf.split("\n");
    this.buf = parts.pop() ?? "";
    return parts.filter((l) => l.length > 0);
  }
}
