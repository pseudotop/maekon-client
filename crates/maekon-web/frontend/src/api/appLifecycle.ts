/**
 * Asks the desktop shell to close Maekon and open it again (#14325).
 *
 * Settings that Maekon reads once at startup, such as a newly saved AI
 * provider, apply in the new process. The shell runs the same graceful
 * shutdown as Quit before it starts the app again, so nothing is cut off
 * halfway. A rejection means the app stays open and the user has to quit
 * and reopen it by hand.
 */
export async function requestAppRestart(): Promise<void> {
  const { invoke } = await import('@tauri-apps/api/core')
  await invoke('request_app_restart')
}
