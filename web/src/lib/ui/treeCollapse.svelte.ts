import { SvelteSet } from 'svelte/reactivity';

export const TREE_COLLAPSED_KEY = 'tagmail.treeCollapsed';

function read(): string[] {
	try {
		const parsed: unknown = JSON.parse(localStorage.getItem(TREE_COLLAPSED_KEY) ?? '[]');
		return Array.isArray(parsed) ? parsed.filter((v) => typeof v === 'string') : [];
	} catch {
		return [];
	}
}

/** Collapsed sidebar tree nodes as `scope:casefolded path`; kept across reloads. */
export const collapsedTree = new SvelteSet<string>(read());

export function treeNodeId(scope: string, path: string): string {
	return `${scope}:${path.toLocaleLowerCase()}`;
}

export function toggleTreeNode(id: string): void {
	if (collapsedTree.has(id)) collapsedTree.delete(id);
	else collapsedTree.add(id);
	try {
		if (collapsedTree.size === 0) localStorage.removeItem(TREE_COLLAPSED_KEY);
		else localStorage.setItem(TREE_COLLAPSED_KEY, JSON.stringify([...collapsedTree]));
	} catch {
		// Storage can be unavailable (private mode); the choice still applies now.
	}
}
