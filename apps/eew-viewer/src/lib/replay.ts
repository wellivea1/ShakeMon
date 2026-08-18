/**
 * The replay clock.
 *
 * The clock is presentation state. It never creates a scientific revision:
 * advancing it only changes which fixed field revision is intersected for
 * display. Rate is bounded so a runaway value cannot outrun the render loop.
 */
export const MIN_RATE = 0.1;
export const MAX_RATE = 8;

export type ReplayState = {
  readonly timeSeconds: number;
  readonly playing: boolean;
  readonly rate: number;
};

export const STEP_SECONDS = 0.1;

export function initialState(startSeconds: number): ReplayState {
  return { timeSeconds: startSeconds, playing: false, rate: 1 };
}

export function clampTime(value: number, minSeconds: number, maxSeconds: number): number {
  if (!Number.isFinite(value)) return minSeconds;
  return Math.min(maxSeconds, Math.max(minSeconds, value));
}

export function clampRate(value: number): number {
  if (!Number.isFinite(value)) return 1;
  return Math.min(MAX_RATE, Math.max(MIN_RATE, value));
}

export function advance(
  state: ReplayState,
  elapsedSeconds: number,
  minSeconds: number,
  maxSeconds: number,
): ReplayState {
  if (!state.playing) return state;
  const next = clampTime(state.timeSeconds + elapsedSeconds * state.rate, minSeconds, maxSeconds);
  // Stop at the end rather than wrapping, so a viewer never sees the scenario
  // silently restart and mistake it for new activity.
  return next >= maxSeconds
    ? { ...state, timeSeconds: maxSeconds, playing: false }
    : { ...state, timeSeconds: next };
}
