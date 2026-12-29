/**
 * Contract v2 of the telemetry, as zod schemas (docs/metrics.md §4.2, §5, §6 in the umbrella): the
 * builds the agent and the viewer say they are, the agent's summary of a session, how an end saw
 * its peer, the agent's events, the viewer's connect attempts and errors.
 * The vocabularies are in `metrics.ts` (import-free, for the Mini App); the messages that carry these
 * are in `agent-ws.ts` and `viewer-ws.ts`, the session reports in `telemetry.ts`; the product events
 * the server records from all of them in `product-events-wire.ts`.
 *
 * Every object here is plain, not strict: a field a newer client adds is dropped by a server whose
 * contract does not know it, never a reason to refuse the frame. Every string is an enum or a short
 * id held to a pattern (`metrics.ts`); the one bounded free text is a client error's `message`.
 */
import { z } from "zod";
import { deviceIdSchema, partyIdSchema, sessionIdSchema } from "./common";
import {
  AGENT_EXIT_KINDS,
  AGENT_VERSION_PATTERN,
  type AgentEventKind,
  BUILD_COMMIT_PATTERN,
  CAPTURE_MODES,
  CLIENT_ENGINES,
  CLIENT_ERROR_KINDS,
  CLIENT_PLATFORM_PATTERN,
  CLIENT_SURFACES,
  CONNECT_ALL_FROM,
  CONNECT_OUTCOMES,
  CONNECT_ROW_HOLDERS,
  CONNECT_SIGNINGS,
  CONNECT_STAGES,
  CONNECT_VIAS,
  DRIVER_INSTALL_OUTCOMES,
  DRIVER_STATES,
  END_DETAIL_CODE_PATTERN,
  GAME_LINE_ACTS,
  GAME_LINES,
  GET_PROGRAM_ACTIONS,
  INPUT_PATHS,
  INVITE_RESENT_OUTCOMES,
  INVITE_WAITING_COUNT_MAX,
  PAIRING_PANEL_CODES,
  PAIRING_PANEL_ENDS,
  PARTY_EXIT_AS,
  PARTY_EXIT_FROMS,
  PAUSE_SOURCES,
  PC_SETTING_KEYS,
  PLACE_HASH_PATTERN,
  PREVIOUS_RECORD_STATES,
  PROGRAM_PLACES,
  RATING_ANSWERS,
  RATING_LIMITS,
  RATING_PLACES,
  RATING_REASONS,
  type RatingAnswer,
  SEND_FILE_RESULTS,
  SESSION_EPISODE_KINDS,
  SETTINGS_SAVE_REASONS,
  SHORT_ID_PATTERN,
  SIGNALING_STATUSES,
  SIGNALING_WAYS,
  SOCKET_ENDS,
  SOCKET_VIAS,
  STACK_HASH_PATTERN,
  TELEGRAM_VERSION_PATTERN,
  TELEMETRY_LIMITS,
  THREAD_NAME_PATTERN,
  UPDATE_OUTCOMES,
  VIEWER_BUILD_PATTERN,
} from "./metrics";
import { RELAY_TRANSPORTS } from "./relay";
import { SECURE_DESKTOP_KINDS, SECURE_DESKTOP_LIMITS } from "./secure-desktop";
import { AGENT_BUILD_CHANNELS } from "./start-failure";
import { KEY_MODES } from "./viewer-keys";

/* --- primitives ---------------------------------------------------------------------------- */

/** Unix milliseconds on the sender's clock: from 1970 to the start of 2100. */
export const epochMsSchema = z.number().int().nonnegative().max(4_102_444_800_000);

/** A counter: whole, never negative. */
const count = z.number().int().nonnegative().max(Number.MAX_SAFE_INTEGER);

/** Milliseconds within a session. */
const sessionMs = z.number().int().nonnegative().max(TELEMETRY_LIMITS.sessionMs);

/** Seconds within a session; fractions allowed (a rung held for 12.5 s). */
const sessionSeconds = z.number().nonnegative().max(TELEMETRY_LIMITS.sessionSeconds);

/** Milliseconds from the viewer's tap on «Подключиться». */
const attemptMs = z.number().int().nonnegative().max(TELEMETRY_LIMITS.attemptMs);

const shortId = z.string().regex(SHORT_ID_PATTERN, "expected a short id: a-z, 0-9, _");

/** An agent's version (`AGENT_VERSION_PATTERN`): the same rule as the start failure beacon's. */
export const agentVersionSchema = z
  .string()
  .max(32)
  .regex(AGENT_VERSION_PATTERN, "a version is major.minor.patch, optionally -prerelease");

/** A commit a build was stamped with (`BUILD_COMMIT_PATTERN`). */
export const buildCommitSchema = z
  .string()
  .regex(BUILD_COMMIT_PATTERN, "a commit is 7 to 40 lowercase hex digits");

/** The Mini App's `BUILD_ID` (`VIEWER_BUILD_PATTERN`). */
export const viewerBuildSchema = z
  .string()
  .regex(VIEWER_BUILD_PATTERN, "a build is 1 to 40 of letters, digits, _ and -");

/** A platform as the viewer names it (`CLIENT_PLATFORM_PATTERN`). */
export const clientPlatformSchema = z
  .string()
  .regex(CLIENT_PLATFORM_PATTERN, "a platform is 1 to 32 of letters, digits, _ . -");

/* --- builds -------------------------------------------------------------------------------- */

/**
 * The agent's build (`agent_hello.build`, `agent_started.build`): what `afklink_core::build_info`
 * stamps — the fields of the diagnostics' `agentBuildSchema` (`diagnostics.ts`) without the label and
 * the time, the version held to its pattern. Without it the server knows a PC's version only from its
 * last `User-Agent`, without the commit, and not per session.
 */
export const agentBuildInfoSchema = z.object({
  version: agentVersionSchema,
  /** Absent or null when the build was not stamped (a plain `cargo build`). */
  commit: buildCommitSchema.nullish(),
  channel: z.enum(AGENT_BUILD_CHANNELS),
  /** Built from a tree with uncommitted changes. Absent: not known. */
  dirty: z.boolean().optional(),
});
export type AgentBuildInfo = z.infer<typeof agentBuildInfoSchema>;

/** How the agent's previous process ended (`AGENT_EXIT_KINDS`), and when, if it knows. */
export const agentLastExitSchema = z.object({
  kind: z.enum(AGENT_EXIT_KINDS),
  /** When it ended, Unix ms on the PC's clock; absent when it does not know (`crash`, `unknown`). */
  at: epochMsSchema.optional(),
});
export type AgentLastExit = z.infer<typeof agentLastExitSchema>;

/**
 * Who the viewer is, as software (`viewer_hello.client`): where it runs, the platform, the engine and
 * the build. With it the server knows each session's surface, platform, engine and build, and records
 * an `app_opened`; without it — a Mini App older than contract v2 — none of them.
 */
export const clientInfoSchema = z.object({
  surface: z.enum(CLIENT_SURFACES),
  platform: clientPlatformSchema,
  engine: z.enum(CLIENT_ENGINES),
  build: viewerBuildSchema,
  /** Telegram's `WebApp.version` (the Bot API level the client speaks); absent on the website. */
  tg_version: z
    .string()
    .max(16)
    .regex(TELEGRAM_VERSION_PATTERN, "a Telegram version is numbers and dots")
    .optional(),
});
export type ClientInfo = z.infer<typeof clientInfoSchema>;

/* --- the agent's summary of a session ------------------------------------------------------ */

/** One thing that happened during a session (`SESSION_EPISODE_KINDS`). */
export const sessionEpisodeSchema = z.object({
  kind: z.enum(SESSION_EPISODE_KINDS),
  /** When it began, in milliseconds since the session's pipeline started. */
  at_ms: sessionMs,
  /** How long it lasted; absent for an instant (a path change, a rung change). */
  dur_ms: sessionMs.optional(),
  /** Why, as a short id: a rung change's reason (`brake`, `bwe`, `cpu`, `viewer`), and so on. */
  code: shortId.optional(),
});
export type SessionEpisode = z.infer<typeof sessionEpisodeSchema>;

/**
 * Input the agent applied, by kind (`INPUT_KINDS`): how many of each — moves to a point (`abs`),
 * relative moves (`rel`), button presses (`buttons`), key presses (`keys`), texts typed (`text`).
 * Counts only: never a key, a character or a position.
 */
export const inputCountsSchema = z.object({
  abs: count,
  rel: count,
  buttons: count,
  keys: count,
  text: count,
});
export type InputCounts = z.infer<typeof inputCountsSchema>;

/**
 * The PC's keyboard layout following what the viewer types as keys, for the session. Each is a number of
 * windows, a window once each time it had the front, and not of keys, which would tell the length of a
 * password: where the window took a layout when asked (`by_request`) or by the person's language hotkey
 * (`by_hotkey`); where a character was on no installed layout (`no_layout`); where a key went on another
 * layout because a switch was not possible or did not take (`not_switched`); where presses were dropped
 * while they waited for one (`dropped`). Of an agent that sets them, absent from an older one: where Caps
 * Lock (`caps_set`) or Num Lock (`num_set`) was pressed for a key. Agent 0.15.0 counted switches and keys
 * instead. Never a key, a character, a language, a window or a time.
 *
 * Of an agent that puts the viewer's language on the PC for the connection, absent from an older one.
 * Languages, not windows: put (`lang_put`, two at most), of those by a guest's key (`lang_put_guest`) and
 * where Windows is set to carry the person's languages to their other PCs (`lang_put_synced`); and, of the connections before this one, not
 * taken away (`lang_left`) and left because the person had made it theirs (`lang_persons`). Windows:
 * where a character was of a language the PC lacks and none was put (`lang_not_put`), and of those,
 * where every layout that has it moves the letters' keys (`letters_move`); where a key went before its
 * language was there (`lang_late`); where the one put did not have the character (`lang_wrong`).
 */
export const layoutFollowCountsSchema = z.object({
  by_request: count,
  by_hotkey: count,
  no_layout: count,
  not_switched: count,
  dropped: count,
  caps_set: count.optional(),
  num_set: count.optional(),
  lang_put: count.optional(),
  lang_put_guest: count.optional(),
  lang_put_synced: count.optional(),
  lang_not_put: count.optional(),
  lang_late: count.optional(),
  lang_left: count.optional(),
  lang_persons: count.optional(),
  lang_wrong: count.optional(),
  letters_move: count.optional(),
});
export type LayoutFollowCounts = z.infer<typeof layoutFollowCountsSchema>;

/**
 * Where a session's quality profile came from: the server's `quality_profile`, or the agent's
 * compiled one — because the server sent none, or what it sent did not validate. Here and not in
 * `quality-profile.ts`, which no module of the index may import (its field map stays out of web
 * bundles; it is the subpath `@afklink/protocol/quality-profile`).
 */
export const QUALITY_PROFILE_SOURCES = ["server", "fallback"] as const;
export type QualityProfileSource = (typeof QUALITY_PROFILE_SOURCES)[number];

/** A rung's encoded height as a key of `rung_s`: `1080`, `720`, `540`. */
const RUNG_KEY_PATTERN = /^\d{2,5}$/;

/** A device-key code in the summary (`END_DETAIL_CODE_PATTERN`): checked against its list by the server. */
const keyCode = z
  .string()
  .regex(END_DETAIL_CODE_PATTERN, "expected a short code: a-z, 0-9, _ and :");

/**
 * The agent's summary of a session (`session_stats.stats.summary`), cumulative like the rest of the
 * report: every report carries the whole session so far, the final one the whole session.
 *
 * Each field is optional on its own: an agent sends what it measures. The golden fixture has every
 * one, so a mirror that drops one fails its round-trip.
 */
export const agentSessionSummarySchema = z.object({
  /**
   * Seconds spent on each rung of the ladder, keyed by the rung's encoded height: `{"1080": 412.5,
   * "720": 31}`. At most `TELEMETRY_LIMITS.rungs` of them.
   */
  rung_s: z
    .record(z.string().regex(RUNG_KEY_PATTERN, "a rung is its encoded height"), sessionSeconds)
    .refine((r) => Object.keys(r).length <= TELEMETRY_LIMITS.rungs, {
      message: `at most ${TELEMETRY_LIMITS.rungs} rungs`,
    })
    .optional(),
  /**
   * Seconds of freeze (docs/metrics.md §3): seconds of motion — the PC sending ≥ 5 frames a second —
   * in which the viewer showed none, from its `vv` reports.
   */
  freeze_s: sessionSeconds.optional(),
  /** What happened, in order; at most `TELEMETRY_LIMITS.episodes`. */
  episodes: z.array(sessionEpisodeSchema).max(TELEMETRY_LIMITS.episodes).optional(),
  /** Episodes past the cap, counted rather than listed. */
  episodes_dropped: count.optional(),
  /** The 95th percentile of the time inside `encode()`, ms; null before the first encode. */
  encode_ms_p95: z.number().nonnegative().max(60_000).nullable().optional(),
  /** Input applied, by kind (`inputCountsSchema`). */
  input: inputCountsSchema.optional(),
  /** How input was applied (`INPUT_PATHS`): `SendInput`, or the HID driver. */
  input_path: z.enum(INPUT_PATHS).optional(),
  /** Times the viewer's input did not reach the window in front (`input_blocked` in the heartbeat). */
  input_blocked_n: count.optional(),
  /** The PC's layout following the viewer's keys (`layoutFollowCountsSchema`); absent when none were typed. */
  layout_follow: layoutFollowCountsSchema.optional(),
  /**
   * The longest an event of the viewer's waited in the PC's own input queue for its turn, ms; not behind
   * typed text or a layout switch, which take their time. As of the last heartbeat; what a full queue
   * sent at once is not in it. Absent when none waited, or from an older agent.
   */
  input_queue_max_ms: sessionMs.optional(),
  /** What the PC captured (`CAPTURE_MODES`). */
  capture_mode: z.enum(CAPTURE_MODES).optional(),
  /** The input driver on the PC (`DRIVER_STATES`). */
  driver: z.enum(DRIVER_STATES).optional(),
  /**
   * Frames held back by the rate's token bucket (`frames_dropped_rate` in the agent): the live counter
   * that replaces `frames_dropped_paced`, which never moved.
   */
  dropped_rate: count.optional(),
  /** Bytes the session's media put on the socket, every path — not the encoder's output. */
  bytes_socket: count.optional(),
  /** Of those, bytes through a TURN relay. */
  bytes_relay: count.optional(),
  /**
   * How the PC reached its own relay (`session_request.pc_relay`), when the session's picture went by
   * it; absent when it did not, and from an agent older than the field.
   */
  pc_relay: z.enum(RELAY_TRANSPORTS).optional(),
  /**
   * The quality profile the session ran on, `"<id>.v<v>"` (`qualityProfileLabel`). Only a length
   * cap, not the label's pattern: the server parses the whole message, and a malformed label must
   * never cost the session's final report.
   */
  quality_profile: z.string().max(48).optional(),
  /** Where it came from: the server's `quality_profile`, or the agent's compiled fallback. */
  quality_profile_source: z.enum(QUALITY_PROFILE_SOURCES).optional(),
  /**
   * Viewer device keys (docs/design/viewer-device-keys-protocol.md §11.1): the session's verdict —
   * `signed`, `unsigned` (no `proof`) or a reason of §11 (`KEY_VERDICTS`) — its `ended_detail`
   * (`SESSION_END_DETAILS`), the base that added the key in this session (`KEY_ADMITS`), and the PC's
   * mode (`KEY_MODES`). The first three are patterned codes, not their enums, like `session_end.detail`:
   * a value a newer agent knows must cost the field, never the final report; the server keeps the ones
   * on their lists. `key_mode` is an enum, like `quality_profile_source`: the server ships before the
   * agent (§12), so it knows a mode before any agent sends it. Absent from an agent older than device keys.
   */
  key_verdict: keyCode.optional(),
  key_detail: keyCode.optional(),
  key_admit: keyCode.optional(),
  key_mode: z.enum(KEY_MODES).optional(),
  /** Whether the PC's display was off when the viewer connected; absent while Windows had not said. */
  display_off_at_connect: z.boolean().optional(),
  /** Milliseconds from that connection until the display came on. */
  display_wake_ms: sessionMs.optional(),
  /** Seconds with the PC's monitor blacked out («Затемнять монитор»); absent when it never was. */
  dark_s: sessionSeconds.optional(),
});
export type AgentSessionSummary = z.infer<typeof agentSessionSummarySchema>;

/* --- how an end saw its peer (§5, §7) ------------------------------------------------------ */

/** A code in `session_end.detail` (`END_DETAIL_CODE_PATTERN`): checked against its list by the server. */
const endDetailCode = z
  .string()
  .regex(END_DETAIL_CODE_PATTERN, "expected a short code: a-z, 0-9, _ and :");

/**
 * What the end that sent `session_end` knows of how it ended (`session_end.detail`): the reason split
 * (`ended_detail`, `SESSION_END_DETAILS`), and how its peer saw the media path — how far it got
 * (`stage`, `PEER_STAGES`), the agent's DTLS verdict (`verdict`, `DTLS_VERDICTS`), how long DTLS
 * waited after ICE, the selected pair's candidate types on both sides (`CANDIDATE_KINDS`) and how the
 * relay was reached (`RELAY_TRANSPORTS`). Kinds and verdicts only: no address, no candidate.
 *
 * Every code is a patterned short id rather than its enum (`END_DETAIL_CODE_PATTERN` says why); the
 * server keeps the ones on their lists.
 */
export const sessionEndDetailSchema = z.object({
  ended_detail: endDetailCode.optional(),
  stage: endDetailCode.optional(),
  verdict: endDetailCode.optional(),
  /** Milliseconds from ICE `connected` to DTLS done; absent when DTLS never came. */
  dtls_after_ice_ms: sessionMs.optional(),
  pair_local_kind: endDetailCode.optional(),
  pair_remote_kind: endDetailCode.optional(),
  relay_transport: endDetailCode.optional(),
});
export type SessionEndDetail = z.infer<typeof sessionEndDetailSchema>;

/**
 * The agent's `session_end.detail`: `sessionEndDetailSchema` and `key_mode`, the PC's
 * «Доверенные устройства» mode at the moment it ended the session — one of `KEY_MODES`. Set by the
 * agent only on its own ends with a reason of docs/design/viewer-device-keys-protocol.md §11
 * (`KEY_END_REASONS`); absent on every other end (`unbound` included) and from an agent older than
 * it. Observe mode ends sessions with §11 reasons too (a person the PC does not see as bound, and a
 * few ends of a bound one), so a §11 end alone does not mean strict. Display only — the line of the
 * §11a copy takes its mode from it; never admission.
 *
 * Agent only: the viewer's `session_end` keeps `sessionEndDetailSchema`, and the server never relays
 * it to the viewer (`viewerEndDetailSchema` is `ended_detail` alone). A patterned code like the rest
 * of `detail`, not `z.enum(KEY_MODES)`: an off-list value must not cost the whole frame — a dropped
 * end would leave the session open until the agent's socket closes. The server keeps only a value of
 * `KEY_MODES` and treats any other as absent (mode null: the line keeps its old mode; a debug log);
 * the end itself goes through.
 */
export const agentSessionEndDetailSchema = sessionEndDetailSchema.extend({
  key_mode: endDetailCode.optional(),
});
export type AgentSessionEndDetail = z.infer<typeof agentSessionEndDetailSchema>;

/**
 * `session_end.detail` from the server to the viewer (docs/design/viewer-device-keys-protocol.md §11):
 * the agent's `ended_detail` alone, relayed once the server held it to its reason's list.
 */
export const viewerEndDetailSchema = sessionEndDetailSchema.pick({ ended_detail: true });
export type ViewerEndDetail = z.infer<typeof viewerEndDetailSchema>;

/* --- the agent's events -------------------------------------------------------------------- */

/** `agent_started`: a process started. */
export const agentStartedPropsSchema = z.object({
  /** This process's random id (`agent_hello.boot_id`). */
  boot_id: z.uuid(),
  /** The first start in this data folder: `identity.json` was created now. */
  first_run: z.boolean(),
  build: agentBuildInfoSchema,
  last_exit: agentLastExitSchema,
  /** Started by Windows' autostart, not by a person. */
  autostart: z.boolean(),
  /**
   * What this start found of the previous process's record (`PREVIOUS_RECORD_STATES`): whether
   * `last_exit` comes from a record, from none, or from a file that held none. Absent from agents
   * before it.
   */
  previous_record: z.enum(PREVIOUS_RECORD_STATES).optional(),
  /**
   * Whether the previous process went down with the PC. `true`: Windows booted afresh within three
   * minutes of its last sign of life (its record's last minute mark, or the file's time) — power
   * lost, a reset, a blue screen, a shutdown or restart. `false`: this Windows boot was running
   * already before that process ran, so it ended on its own (or across a fast startup, which resumes
   * Windows rather than booting it afresh). Absent when it cannot be told: no record, no boot time,
   * clocks that disagree, or a boot later than those three minutes — the process may have died alone
   * long before, or the PC slept and lost power asleep. A verdict only, never the boot time itself.
   */
  pc_restarted: z.boolean().optional(),
  /**
   * What the previous process's record says of settings that did not reach the disk. Absent when each
   * was written in time, when there is no record, and from agents before it. Counts only: never which
   * setting, a path or the error.
   */
  settings_save: z
    .object({
      /** How many times a change was still not written after a second, or at the exit. */
      failed: z.number().int().min(1).max(1000),
      /** How many of those were written later in that run. */
      recovered: z.number().int().nonnegative().max(1000),
      /** At the end of that run a change was in memory only, so it was lost with the process. */
      left: z.boolean(),
      /** What the disk refused the last of them for (`SETTINGS_SAVE_REASONS`). */
      why: z.enum(SETTINGS_SAVE_REASONS),
    })
    .optional(),
});

/** `agent_crashed`: the previous process panicked; its summary, sent by the next start. */
export const agentCrashedPropsSchema = z.object({
  version: agentVersionSchema,
  /** The panic's location (file, line, column) hashed: the same place hashes the same. */
  place_hash: z.string().regex(PLACE_HASH_PATTERN, "a place hash is 8 to 64 lowercase hex digits"),
  /** The panicking thread's name. */
  thread: z.string().regex(THREAD_NAME_PATTERN, "a thread name is 1 to 32 of A-Z a-z 0-9 _ . : -"),
  /** How long the process had run. */
  uptime_s: z.number().int().nonnegative().max(TELEMETRY_LIMITS.uptimeSeconds),
  /** The crashed process's `boot_id`, when it wrote one. */
  boot_id: z.uuid().optional(),
});

/** `update_finished`: an update ended, confirmed or rolled back (`state.json` on the PC). */
export const updateFinishedPropsSchema = z.object({
  from: agentVersionSchema,
  to: agentVersionSchema,
  outcome: z.enum(UPDATE_OUTCOMES),
  /** Why it rolled back, as a short id; absent when confirmed. */
  reason: shortId.optional(),
});

/** `driver_install_finished`: the input driver's installer ended. */
export const driverInstallFinishedPropsSchema = z.object({
  outcome: z.enum(DRIVER_INSTALL_OUTCOMES),
  /** The step it ended at, as a short id (`uac`, `msiexec`, `verify`). */
  step: shortId,
  /** `msiexec`'s exit code or an HRESULT, when there is one. */
  code: z.number().int().min(-2_147_483_648).max(4_294_967_295).optional(),
  /** How long it took. */
  ms: sessionMs,
});

/** `pc_setting_changed`: the owner changed a setting on the PC (`PC_SETTING_KEYS`). */
export const pcSettingChangedPropsSchema = z.object({
  key: z.enum(PC_SETTING_KEYS),
  /** The new value: a switch's state, or a short id (`log_level`: `debug`, `info`, `off`). */
  value: z.union([z.boolean(), shortId]),
});

/**
 * `secure_desktop_ended`: an episode of the PC's input on another Windows desktop ended
 * (`secure-desktop.ts`) — in a session or not. Its `agent_event.at` is the episode's start.
 *
 * `session_id`: present exactly when a session of this PC was live at some moment of the episode —
 * the one live when the episode started, otherwise the first that started during it; the server
 * writes it to the event's `session_id` column. Absent — the episode was outside any session.
 * `game_only`: the PC's «Только игра» was on when the episode started; absent from an agent that
 * does not say.
 *
 * The agent measures `duration_ms` itself, from leaving the ordinary desktop to coming back to it,
 * and reports an episode longer than `SECURE_DESKTOP_LIMITS.durationMaxMs` at that bound.
 */
export const secureDesktopEndedPropsSchema = z.object({
  /** Which desktop had the input (`SECURE_DESKTOP_KINDS`); not `kind`, which is the event's. */
  desktop: z.enum(SECURE_DESKTOP_KINDS),
  duration_ms: z.number().int().nonnegative().max(SECURE_DESKTOP_LIMITS.durationMaxMs),
  session_id: sessionIdSchema.optional(),
  game_only: z.boolean().optional(),
});
/** `secure_desktop_ended` as `events` keeps it: `session_id` is the row's column, not a prop. */
export const secureDesktopEndedStoredPropsSchema = secureDesktopEndedPropsSchema.omit({
  session_id: true,
});

/**
 * `pause_changed`: the PC was paused, or its pause lifted (docs/design/pause.md in the umbrella). Only
 * a real change: a second press on a paused PC is none, and neither is a restart, which keeps the
 * pause. How long a pause lasted is the server's to count, from the pair of events.
 */
export const pauseChangedPropsSchema = z.object({
  /** The state after the change: true — paused, false — lifted. */
  paused: z.boolean(),
  source: z.enum(PAUSE_SOURCES),
});

/** `pairing_panel_closed`: the PC window's pairing panel closed, once per opening. */
export const pairingPanelClosedPropsSchema = z.object({
  end: z.enum(PAIRING_PANEL_ENDS),
  /** Whether the code was withheld (`PAIRING_PANEL_CODES`), never the code itself. */
  code: z.enum(PAIRING_PANEL_CODES),
});

/**
 * `game_line`: the line about a game on the main view of the AFKLink window
 * (docs/design/game-closed-card.md in the umbrella) was shown, pressed or dismissed. Which line and
 * what became of it, never which game.
 */
export const gameLinePropsSchema = z.object({
  line: z.enum(GAME_LINES),
  act: z.enum(GAME_LINE_ACTS),
});

/** Each agent event's props, by kind (`AGENT_EVENT_KINDS`). */
export const AGENT_EVENT_PROPS = {
  agent_started: agentStartedPropsSchema,
  agent_crashed: agentCrashedPropsSchema,
  update_finished: updateFinishedPropsSchema,
  driver_install_finished: driverInstallFinishedPropsSchema,
  pc_setting_changed: pcSettingChangedPropsSchema,
  secure_desktop_ended: secureDesktopEndedPropsSchema,
  pause_changed: pauseChangedPropsSchema,
  pairing_panel_closed: pairingPanelClosedPropsSchema,
  game_line: gameLinePropsSchema,
} as const satisfies Record<AgentEventKind, z.ZodObject>;

/* --- the viewer's connect attempt ---------------------------------------------------------- */

/** Each stage's mark, milliseconds from the tap (`CONNECT_STAGES`); a stage not reached is left out. */
export const connectMarksSchema = z.object({
  chunk: attemptMs.optional(),
  connect: attemptMs.optional(),
  session_created: attemptMs.optional(),
  answer: attemptMs.optional(),
  ice: attemptMs.optional(),
  dtls: attemptMs.optional(),
  first_rtp: attemptMs.optional(),
  first_decoded: attemptMs.optional(),
  first_presented: attemptMs.optional(),
});
export type ConnectMarks = z.infer<typeof connectMarksSchema>;

/** A counter of an attempt's page events (`TELEMETRY_LIMITS.attemptEvents`). */
const attemptCount = z.number().int().nonnegative().max(TELEMETRY_LIMITS.attemptEvents);

/**
 * One socket that was the viewer's signaling socket at some moment of an attempt, or a spare in flight
 * beside it (`signaling.sockets`). Its own times are milliseconds from its creation, bounded like a
 * session's: a socket carried over from before the tap may be days old. A time is left out when it
 * never came.
 */
export const attemptSocketSchema = z.object({
  /** The way it went (`SOCKET_VIAS`): `own` on a page with no box. */
  via: z.enum(SOCKET_VIAS),
  /**
   * Opened as a spare beside a socket still connecting (the viewer's race: whichever opened first said
   * hello, the other ended `lost_race`). A spare that won, or took the place of one its watchdog gave
   * up on, is current from then and keeps the mark.
   */
  spare: z.literal(true).optional(),
  /** It was created before the tap (carried over into the attempt); `created_ms` is then 0. */
  before_tap: z.literal(true).optional(),
  /** From the tap to its `new WebSocket`. */
  created_ms: attemptMs,
  /** From its creation to its `open`, its `viewer_ready`, its `error` and its `close`. */
  open_ms: sessionMs.optional(),
  ready_ms: sessionMs.optional(),
  error_ms: sessionMs.optional(),
  close_ms: sessionMs.optional(),
  /** From its creation to when it stopped being the current socket (`end`). */
  end_ms: sessionMs.optional(),
  /**
   * The browser's `CloseEvent.code` (1000–4999: 1006 for a connection lost, 1005 for none given, 4xxx
   * the server's). Its `reason` text is never sent. May come after `end`: a socket given up on still
   * says how it finally closed, if it did before the attempt ended.
   */
  close_code: z.number().int().min(1000).max(4999).optional(),
  /**
   * How it stopped being the current socket, or a spare in flight (`SOCKET_ENDS`); absent: still
   * current, or in flight, at the end.
   */
  end: z.enum(SOCKET_ENDS).optional(),
  /** Its `readyState` at the attempt's end (0 connecting … 3 closed), for the socket current then. */
  state_at_end: z.number().int().min(0).max(3).optional(),
});
export type AttemptSocket = z.infer<typeof attemptSocketSchema>;

/**
 * What the signaling socket did during an attempt (`connect_attempt.signaling`): its status at the
 * tap, every socket that was current at some moment of it or a spare beside one, in the order they
 * were made, and what the page and the network did
 * meanwhile — the story behind a `fail_stage` `connect` (no `viewer_ready` came). Codes, counters and
 * times only: no address, no host, no close reason, nothing about the person.
 *
 * Past `TELEMETRY_LIMITS.attemptSockets` sockets the first `attemptSockets - 1` and the last one are
 * listed (the start of the story and where it ended) and the rest counted in `sockets_dropped`.
 */
export const connectSignalingSchema = z.object({
  /**
   * Only for an attempt carried across a reload (its viewer's code was gone after a deploy, and the
   * page reloaded itself to finish the Connect): milliseconds from the tap to when this page picked the
   * attempt up and the story started. The «at the tap» fields below are then the pickup's, the counts
   * start there, and the sockets of the page before the reload are not in it.
   */
  picked_up_ms: attemptMs.optional(),
  /** The socket's status at the tap (`SIGNALING_STATUSES`). */
  at_tap: z.enum(SIGNALING_STATUSES),
  /** The socket current at the tap was created this long before it. */
  tap_socket_age_ms: sessionMs.optional(),
  /** At the tap a reconnect waited out its backoff: this much of it was left. */
  tap_backoff_ms: attemptMs.optional(),
  /** At the tap the hello's credential was on its way (the website's one-time ticket). */
  tap_hello_pending: z.literal(true).optional(),
  sockets: z.array(attemptSocketSchema).max(TELEMETRY_LIMITS.attemptSockets),
  /** Sockets past the cap, counted rather than listed. */
  sockets_dropped: attemptCount.optional(),
  /** `navigator.onLine` at the tap and at the end. */
  online_at_tap: z.boolean(),
  online_at_end: z.boolean(),
  /** The browser's `offline` and `online` events during the attempt. */
  offline_events: attemptCount,
  online_events: attemptCount,
  /** The page was hidden at the tap; its visibility changes during the attempt; time spent hidden. */
  hidden_at_tap: z.boolean(),
  visibility_changes: attemptCount,
  hidden_ms: attemptMs,
  /** On a page with the RU entry's box: the way at the tap and at the end, and changes seen between. */
  way_at_tap: z.enum(SIGNALING_WAYS).optional(),
  way_at_end: z.enum(SIGNALING_WAYS).optional(),
  way_switches: attemptCount.optional(),
});
export type ConnectSignaling = z.infer<typeof connectSignalingSchema>;

/**
 * One attempt to connect, from the tap on «Подключиться» to the first frame shown or the end: sent
 * once, as soon as it ended (`connect_attempt` on the socket, or `POST /api/viewer/attempt`).
 */
export const connectAttemptShape = {
  /** A random id, made at the tap. Repeats of one attempt (the socket and the beacon) count once. */
  attempt_id: z.uuid(),
  outcome: z.enum(CONNECT_OUTCOMES),
  /** With `fail` and `cancel`: the first stage it did not reach. */
  fail_stage: z.enum(CONNECT_STAGES).optional(),
  /**
   * Why, as the code the viewer was given: an error code answering `connect` (`device_offline`,
   * `not_bound`) or the session's end reason (`paused_on_pc`, `superseded`, `viewer_connect_timeout`).
   */
  fail_code: z
    .string()
    .regex(/^[a-z0-9_]{1,64}$/, "a code is 1 to 64 of a-z, 0-9, _")
    .optional(),
  marks: connectMarksSchema,
  /**
   * When it ended, milliseconds from the tap: the first frame shown (`ok`), the person backing out
   * (`cancel`), the failure (`fail`). What tells a cancel in the first 5 s — not an honest attempt
   * (docs/metrics.md §3) — from one after a long wait; the marks alone end at the last stage reached.
   */
  outcome_ms: attemptMs.optional(),
  /** Whether the list showed the PC online at the tap. */
  pc_online: z.boolean().optional(),
  /**
   * A step of «Подключить все» (docs/design/multi-pc.md §7), not a press of its own: the `n`-th of `of`
   * PCs, and where the one press was. Its steps tell the rest: how many it asked, which were passed over
   * and why (`fail_code`), where the person stopped it (`cancel`). Absent from an ordinary connect.
   */
  all: z
    .object({
      n: z.number().int().min(1).max(32),
      of: z.number().int().min(2).max(32),
      from: z.enum(CONNECT_ALL_FROM),
    })
    .optional(),
  /** The PC it was for. */
  device_id: deviceIdSchema.optional(),
  /** The session it got, once `session_created` came. */
  session_id: sessionIdSchema.optional(),
  /** Who the viewer is, for an attempt sent before (or without) a hello. */
  client: clientInfoSchema.optional(),
  /**
   * What the signaling socket did during the attempt (`connectSignalingSchema`); absent from a viewer
   * older than the field. A server older than the field drops it unread: `z.object` strips the keys it
   * does not know, so the rest of the attempt is taken as before.
   */
  signaling: connectSignalingSchema.optional(),
  /**
   * How far signing the offer got (`CONNECT_SIGNINGS`). A value this server does not know is dropped
   * alone, never the attempt with it; a server older than the field strips it.
   */
  signing: z.enum(CONNECT_SIGNINGS).optional().catch(undefined),
  /**
   * Who the list's row said controls the PC at the tap (`CONNECT_ROW_HOLDERS`). A value this server
   * does not know is dropped alone, never the attempt with it; a server older than the field strips it.
   */
  row_holder: z.enum(CONNECT_ROW_HOLDERS).optional().catch(undefined),
  /**
   * Where it was pressed (`CONNECT_VIAS`); absent: in the list, by a link, or from an older viewer. A
   * value this server does not know is dropped alone, never the attempt with it; a server older than
   * the field strips it.
   */
  via: z.enum(CONNECT_VIAS).optional().catch(undefined),
};
export const connectAttemptSchema = z.object(connectAttemptShape);
export type ConnectAttempt = z.infer<typeof connectAttemptSchema>;

/* --- the viewer's errors ------------------------------------------------------------------- */

/**
 * An error the viewer caught (`client_error` on the socket, or `POST /api/viewer/client-error`): its
 * kind, the build and platform it happened on, the error's own message and a hash of its stack.
 */
export const clientErrorShape = {
  kind: z.enum(CLIENT_ERROR_KINDS),
  build: viewerBuildSchema,
  platform: clientPlatformSchema,
  /**
   * The error's message, at most `TELEMETRY_LIMITS.errorMessageChars` characters: the one bounded free
   * text of the telemetry. The error's own words (`TypeError: …`), never anything a person typed.
   * Dropped by the server when the sender could not sign in.
   */
  message: z.string().max(TELEMETRY_LIMITS.errorMessageChars).optional(),
  /** A hash of the stack, so one bug is one row however often it happens. */
  stack_hash: z.string().regex(STACK_HASH_PATTERN, "a stack hash is 8 to 64 lowercase hex digits"),
  surface: z.enum(CLIENT_SURFACES).optional(),
  engine: z.enum(CLIENT_ENGINES).optional(),
};
export const clientErrorSchema = z.object(clientErrorShape);
export type ClientError = z.infer<typeof clientErrorSchema>;

/* --- getting the program onto the PC ------------------------------------------------------- */

/** The answer to `POST /api/viewer/send-file` (`VIEWER_SEND_FILE_PATH`), which takes no body. */
export const sendFileResponseSchema = z.object({ result: z.enum(SEND_FILE_RESULTS) });
export type SendFileResponse = z.infer<typeof sendFileResponseSchema>;

/** `get_program`'s props, and the body of its beacon (`VIEWER_GET_PROGRAM_PATH`). */
export const getProgramShape = {
  action: z.enum(GET_PROGRAM_ACTIONS),
  place: z.enum(PROGRAM_PLACES),
};
/** Body of `POST /api/viewer/get-program` (`VIEWER_GET_PROGRAM_PATH`). */
export const getProgramSchema = z.object(getProgramShape);
export type GetProgram = z.infer<typeof getProgramSchema>;

/* --- the session rating -------------------------------------------------------------------- */

/**
 * What one answer to «Как прошёл сеанс?» says (`session_rated`'s props, and the body below without its
 * ids and clock):
 *
 *   answer            `good`, `bad` or `skipped` (`RATING_ANSWERS`)
 *   reason            what went wrong (`RATING_REASONS`), only with `bad`; `null` — none picked
 *   place             where it was asked: the person's own exit; `end` from old tabs (`RATING_PLACES`)
 *   visit_visible_ms  milliseconds of picture in the visit — every session of one viewer screen
 *   visit_sessions    how many sessions the visit had (reconnects make more than one)
 *   report_id         the receipt of a report sent from the card (`diagnosticsReceiptSchema`), only
 *                     with `bad`; `null` — none
 *   ask_n             this device's count of asks, this one included: does the tenth still get answers
 *
 * A 👎 is sent at the tap, its reason and its report as later events of the same session; analytics
 * takes the newest. `reason` and `report_id` with anything but `bad` are refused (`ratingRuleCheck`).
 */
export const sessionRatingPropsShape = {
  answer: z.enum(RATING_ANSWERS),
  reason: z.enum(RATING_REASONS).nullable(),
  place: z.enum(RATING_PLACES),
  visit_visible_ms: z.number().int().nonnegative().max(RATING_LIMITS.visitVisibleMsMax),
  visit_sessions: z.number().int().min(1).max(RATING_LIMITS.visitSessionsMax),
  report_id: z.uuid().nullable(),
  ask_n: z.number().int().min(1).max(RATING_LIMITS.askNMax),
};

/**
 * The one rule across fields: a reason and a report belong to a 👎 alone. Shared by the body and the
 * stored event, so neither takes `good` with a reason.
 */
export const ratingRuleCheck = (
  r: {
    answer: RatingAnswer;
    reason?: string | null | undefined;
    report_id?: string | null | undefined;
  },
  ctx: z.RefinementCtx,
): void => {
  if (r.answer === "bad") return;
  if (r.reason != null) {
    ctx.addIssue({ code: "custom", path: ["reason"], message: "a reason only with answer bad" });
  }
  if (r.report_id != null) {
    ctx.addIssue({ code: "custom", path: ["report_id"], message: "a report only with answer bad" });
  }
};

/**
 * Body of `POST /api/viewer/rating` (`VIEWER_RATING_PATH`): the answer's props, plus the session it is
 * about (the visit's last), the PC, and the viewer's clock at the tap. `reason` and `report_id` may be
 * left out (as `null`). Plain, as every body here: a key a newer Mini App adds is dropped, never a
 * reason to lose the answer; a reason or a report with `good` or `skipped` is `400`. Who rated is the
 * signed-in viewer, never a field of the body (a `telegram_user_id` in it is dropped like any unknown
 * key).
 */
export const sessionRatingSchema = z
  .object({
    session_id: sessionIdSchema,
    device_id: deviceIdSchema,
    answer: sessionRatingPropsShape.answer,
    reason: sessionRatingPropsShape.reason.optional(),
    place: sessionRatingPropsShape.place,
    visit_visible_ms: sessionRatingPropsShape.visit_visible_ms,
    visit_sessions: sessionRatingPropsShape.visit_sessions,
    report_id: sessionRatingPropsShape.report_id.optional(),
    ask_n: sessionRatingPropsShape.ask_n,
    client_time: epochMsSchema,
  })
  .superRefine(ratingRuleCheck);
export type SessionRating = z.infer<typeof sessionRatingSchema>;

/* --- confirming this device ---------------------------------------------------------------- */

/** Body of `POST /api/viewer/key-confirm` (`VIEWER_KEY_CONFIRM_PATH`): the refused session. */
export const keyConfirmPressedSchema = z.object({ session_id: sessionIdSchema });
export type KeyConfirmPressed = z.infer<typeof keyConfirmPressedSchema>;

/* --- leaving a party ----------------------------------------------------------------------- */

/** Body of `POST /api/viewer/party-exit` (`VIEWER_PARTY_EXIT_PATH`), and `party_exit_opened`'s props. */
export const partyExitOpenedSchema = z.object({
  party_id: partyIdSchema,
  from: z.enum(PARTY_EXIT_FROMS),
  as: z.enum(PARTY_EXIT_AS),
});
export type PartyExitOpened = z.infer<typeof partyExitOpenedSchema>;
/* --- invites: «Ждём ответа», a link sent again --------------------------------------------- */

/** `invite_waiting_shown`'s props: how many rows, at most `INVITE_WAITING_COUNT_MAX`. */
export const inviteWaitingShownPropsShape = {
  count: z.number().int().min(1).max(INVITE_WAITING_COUNT_MAX),
};
/** `invite_resent`'s props: how the second share ended. */
export const inviteResentPropsShape = { outcome: z.enum(INVITE_RESENT_OUTCOMES) };

/** Body of `POST /api/viewer/invite-seen` (`VIEWER_INVITE_SEEN_PATH`): never a PC or an invite's id. */
export const inviteSeenSchema = z.discriminatedUnion("kind", [
  z.object({ kind: z.literal("waiting_shown"), ...inviteWaitingShownPropsShape }),
  z.object({ kind: z.literal("resent"), ...inviteResentPropsShape }),
]);
export type InviteSeen = z.infer<typeof inviteSeenSchema>;
