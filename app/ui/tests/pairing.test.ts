import { describe, expect, test } from "bun:test";

import { ceilingIn, pairingView } from "../src/lib/pairing";

describe("pairingView", () => {
  const status = { withheld: false, hasCode: false, connected: true, stalled: false };

  test("withheld comes before everything else", () => {
    for (const hasCode of [true, false]) {
      for (const connected of [true, false]) {
        for (const stalled of [true, false]) {
          expect(pairingView({ withheld: true, hasCode, connected, stalled })).toBe("withheld");
        }
      }
    }
  });

  test("a code, else why there is none", () => {
    expect(pairingView({ ...status, hasCode: true })).toBe("code");
    expect(pairingView({ ...status, hasCode: true, connected: false })).toBe("code");
    expect(pairingView(status)).toBe("waiting");
    expect(pairingView({ ...status, stalled: true })).toBe("stalled");
    expect(pairingView({ ...status, connected: false, stalled: true })).toBe("offline");
  });
});

describe("ceilingIn", () => {
  test("the time left, whether the code was withheld or not", () => {
    for (const returned of [true, false]) expect(ceilingIn(5_000, returned, 1_000)).toBe(4_000);
  });

  test("past the ceiling: expired when it returned, the clocks' when it has just come", () => {
    for (const now of [5_000, 9_000]) {
      expect(ceilingIn(5_000, true, now)).toBe(0);
      expect(ceilingIn(5_000, false, now)).toBeNull();
    }
  });
});
