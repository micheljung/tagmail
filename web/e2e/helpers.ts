import { expect, test as base, type Locator, type Page } from '@playwright/test';
import { PASSWORD } from './mock/fixture.ts';

export interface CspViolation {
	directive: string;
	blocked: string;
	target: string;
	page: string;
}

/**
 * SvelteKit's route announcer carries an inline style attribute in its
 * template; the violation reports the document as its target. app.css
 * styles the announcer instead.
 */
const KNOWN_INLINE_STYLE_TARGETS = new Set(['svelte-announcer', '']);

export const test = base.extend<{ cspViolations: CspViolation[] }>({
	cspViolations: [
		async ({ page }, use) => {
			await page.request.post('/__mock/reset');
			const found: CspViolation[] = [];
			await page.exposeFunction('__reportCsp', (v: CspViolation) => found.push(v));
			await page.addInitScript(() => {
				document.addEventListener('securitypolicyviolation', (e) => {
					const target = e.target instanceof Element ? e.target.id : '';
					void (
						window as unknown as { __reportCsp: (v: CspViolation) => Promise<void> }
					).__reportCsp({
						directive: e.violatedDirective,
						blocked: e.blockedURI,
						target,
						page: location.pathname
					});
				});
			});
			await use(found);
			const unexpected = found.filter(
				(v) =>
					!v.page.startsWith('/api/') &&
					!(v.directive === 'style-src-attr' && KNOWN_INLINE_STYLE_TARGETS.has(v.target))
			);
			expect(unexpected, 'Content-Security-Policy violations').toEqual([]);
		},
		{ auto: true }
	]
});

export { expect };

declare global {
	interface Window {
		__tauriEmit(event: string, payload: unknown): void;
		__tauriListening(event: string): number;
	}
}

/**
 * Runs the SPA as the desktop app does: fake Tauri globals (event listen
 * only, like the `core:event:default` capability) and the mock's
 * `/api/desktop/*` routes.
 */
export async function asDesktop(page: Page, state: Record<string, unknown> = {}): Promise<void> {
	await page.request.post('/__mock/desktop', { data: state });
	await page.addInitScript(() => {
		const callbacks = new Map<number, (event: unknown) => void>();
		const listeners = new Map<string, number[]>();
		let next = 1;
		const w = window as unknown as Record<string, unknown>;
		w.__TAURI_INTERNALS__ = {
			transformCallback(callback: (event: unknown) => void) {
				const id = next++;
				callbacks.set(id, callback);
				return id;
			},
			unregisterCallback(id: number) {
				callbacks.delete(id);
			},
			invoke(cmd: string, args: { event: string; handler: number }) {
				if (cmd === 'plugin:event|listen') {
					listeners.set(args.event, [...(listeners.get(args.event) ?? []), args.handler]);
					return Promise.resolve(args.handler);
				}
				if (cmd === 'plugin:event|unlisten') return Promise.resolve();
				return Promise.reject(new Error(`unexpected command ${cmd}`));
			}
		};
		w.__TAURI_EVENT_PLUGIN_INTERNALS__ = {
			unregisterListener(event: string, id: number) {
				listeners.set(
					event,
					(listeners.get(event) ?? []).filter((h) => h !== id)
				);
			}
		};
		w.__tauriListening = (event: string) => (listeners.get(event) ?? []).length;
		w.__tauriEmit = (event: string, payload: unknown) => {
			for (const id of listeners.get(event) ?? []) callbacks.get(id)?.({ event, id, payload });
		};
	});
}

export async function signIn(page: Page): Promise<void> {
	const resp = await page.request.post('/api/auth/login', {
		data: { password: PASSWORD },
		headers: { 'X-Requested-With': 'tagmail' }
	});
	expect(resp.ok()).toBe(true);
}

/** Waits until the app's change feed is open, so mail delivered next is not missed. */
export async function streamOpen(page: Page): Promise<void> {
	await expect
		.poll(async () => {
			const streams = (await (await page.request.get('/__mock/streams')).json()) as {
				open: number;
			};
			return streams.open;
		})
		.toBeGreaterThan(0);
}

export function list(page: Page, name = 'Inbox') {
	return page.getByRole('listbox', { name });
}

export function row(page: Page, index: number) {
	return page.locator(`[role="option"][data-index="${index}"]`);
}

export async function openInbox(page: Page): Promise<void> {
	await signIn(page);
	await page.goto('/inbox');
	await expect(row(page, 0).locator('[data-loaded]')).toBeVisible();
}

/**
 * The font size (px) that most text in an email frame has: walks the frame's
 * text nodes (whitespace-only nodes and `script`/`style` skipped), sums their
 * length per computed `font-size`, and returns the size with the largest sum.
 * With `selector`, only text inside matching elements counts. 0 when none.
 */
export async function dominantTextPx(frame: Locator, selector?: string): Promise<number> {
	return frame.evaluate((el, selector) => {
		const doc = (el as HTMLIFrameElement).contentDocument!;
		const roots = selector ? [...doc.querySelectorAll(selector)] : [doc.body];
		const totals = new Map<number, number>();
		for (const root of roots) {
			const walker = doc.createTreeWalker(root, NodeFilter.SHOW_TEXT);
			for (let node = walker.nextNode(); node; node = walker.nextNode()) {
				const text = (node.nodeValue ?? '').trim();
				const parent = node.parentElement;
				if (!text || !parent || parent.closest('script,style')) continue;
				const px = parseFloat(doc.defaultView!.getComputedStyle(parent).fontSize);
				totals.set(px, (totals.get(px) ?? 0) + text.length);
			}
		}
		let best = 0;
		let bestLength = 0;
		for (const [px, length] of totals) {
			if (length > bestLength) {
				best = px;
				bestLength = length;
			}
		}
		return best;
	}, selector);
}
