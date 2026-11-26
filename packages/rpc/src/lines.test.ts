import { expect, it } from "vitest";
import { LineSplitter } from "./lines";

it("joins lines split across chunks and drops blanks", () => {
  const s = new LineSplitter();
  expect(s.push('{"a":1}\n{"b"')).toEqual(['{"a":1}']);
  expect(s.push(":2}\n\n")).toEqual(['{"b":2}']);
  expect(s.push(Buffer.from("x\ny\nz"))).toEqual(["x", "y"]);
  expect(s.push("\n")).toEqual(["z"]);
});
