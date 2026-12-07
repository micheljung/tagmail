import { navigate } from './navigate.ts';

/**
 * `page.state.appIndex` of the current entry, kept by the app layout, so a
 * Back control can tell whether history.back() stays inside the app.
 */
let appIndex = 0;

export function setAppIndex(index: number): void {
	appIndex = index;
}

export function appIndexNow(): number {
	return appIndex;
}

/** Back within the app, or to `fallback` when the app was entered here. */
export function appBack(fallback: string): void {
	if (appIndex > 0) history.back();
	else void navigate(fallback);
}
