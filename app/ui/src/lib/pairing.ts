/**
 * What the pairing dialog shows. `withheld`: a session other than the owner's from a confirmed
 * device runs, and a placeholder stands where the code would. `code`: the digits and the QR.
 * `waiting`: the code is on its way. `offline`: signaling is down, the code died with the
 * connection, and the agent asks for a new one when it is back. `stalled`: nothing came in time.
 */
export type PairingView = "withheld" | "code" | "waiting" | "offline" | "stalled";

/** The view for a status; `withheld` before every other. */
export function pairingView(s: {
  withheld: boolean;
  hasCode: boolean;
  connected: boolean;
  stalled: boolean;
}): PairingView {
  if (s.withheld) return "withheld";
  if (s.hasCode) return "code";
  if (!s.connected) return "offline";
  return s.stalled ? "stalled" : "waiting";
}

/**
 * How long until the code reaches its ceiling `expiresAt` by this PC's clock (ms), 0 once past it.
 * Null when nothing is to be done about it: a code past its ceiling as soon as it comes says the
 * clocks disagree, not that it expired. One that `returned` after being withheld did expire.
 */
export function ceilingIn(expiresAt: number, returned: boolean, now: number): number | null {
  const left = expiresAt - now;
  if (left > 0) return left;
  return returned ? 0 : null;
}
