export const FIRST_RUN_KEY = 'werc.first-run.v1';
export type FirstRunStep = 'wechat' | 'prepare' | 'bot' | 'done';
type FirstRunState = FirstRunStep | 'complete' | 'dismissed';
export function readFirstRun(): FirstRunState {
  try {
    const value = localStorage.getItem(FIRST_RUN_KEY);
    return ['prepare', 'bot', 'done', 'complete', 'dismissed'].includes(value ?? '') ? value as FirstRunState : 'wechat';
  } catch { return 'wechat'; }
}
export function firstRunShouldOpen() {
  const state = readFirstRun();
  return state !== 'complete' && state !== 'dismissed';
}
export function saveFirstRun(step: FirstRunState) {
  try { localStorage.setItem(FIRST_RUN_KEY, step); } catch { /* The current session can still finish. */ }
}
