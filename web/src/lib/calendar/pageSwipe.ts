import { SwipeTracker, capture, point, swallowNextClick, type SwipeDirection } from '../list/swipe';

export interface PageSwipeParams {
	/** The page follows the finger; 0 with `settling` means a snap back. */
	onmove: (dx: number, settling: boolean) => void;
	/** The swipe turned the page; the offset stays until the caller resets it. */
	oncommit: (direction: SwipeDirection) => void;
}

/**
 * Svelte action turning a touch swipe across the node into a page turn.
 * Vertical pans stay with the browser, so the node wants `touch-action: pan-y`.
 */
export function pageSwipe(node: HTMLElement, params: PageSwipeParams) {
	let current = params;
	const tracker = new SwipeTracker(
		() => node.getBoundingClientRect().width,
		() => ({ left: true, right: true })
	);

	const onDown = (e: PointerEvent) => void tracker.down(point(e));
	const onMove = (e: PointerEvent) => {
		const wasSwiping = tracker.swiping;
		if (!tracker.move(point(e))) return;
		if (!wasSwiping) capture(node, e.pointerId);
		current.onmove(tracker.dx, false);
	};
	const onUp = (e: PointerEvent) => {
		const outcome = tracker.up(point(e));
		if (outcome.kind === 'none') return;
		swallowNextClick(node);
		if (outcome.kind === 'commit') current.oncommit(outcome.direction);
		else current.onmove(0, true);
	};
	const onCancel = () => {
		if (tracker.cancel().kind === 'snapBack') current.onmove(0, true);
	};

	node.addEventListener('pointerdown', onDown);
	node.addEventListener('pointermove', onMove);
	node.addEventListener('pointerup', onUp);
	node.addEventListener('pointercancel', onCancel);
	return {
		update(next: PageSwipeParams) {
			current = next;
		},
		destroy() {
			node.removeEventListener('pointerdown', onDown);
			node.removeEventListener('pointermove', onMove);
			node.removeEventListener('pointerup', onUp);
			node.removeEventListener('pointercancel', onCancel);
		}
	};
}
