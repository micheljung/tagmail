import type { LabelDto, MailboxDto } from '@tagmail/api-types';

/**
 * One level of the sidebar tree. `folder` and `label` can both be set when a
 * folder and a label share the path (two rows); a node with neither is
 * synthetic: a path prefix that only groups its children.
 */
export interface TreeNode {
	segment: string;
	/** Display path up to this node, levels separated by `/`. */
	path: string;
	folder?: MailboxDto;
	label?: LabelDto;
	children: TreeNode[];
}

export interface TreeInput {
	mailboxes: readonly MailboxDto[];
	labels: readonly LabelDto[];
	showHidden: boolean;
}

/** A custom folder the tree shows: no role, and hidden only when asked for. */
export function isTreeFolder(m: MailboxDto, showHidden: boolean): boolean {
	return m.role === null && (showHidden || !m.hidden);
}

/**
 * Folders (by `path`) and labels (by name) as one tree; paths merge
 * case-insensitively, and children sort by name. System mailboxes (any
 * `role`) never enter it.
 */
export function buildTree({ mailboxes, labels, showHidden }: TreeInput): TreeNode[] {
	const roots: TreeNode[] = [];
	const index = new Map<string, TreeNode>();

	function nodeAt(segments: string[]): TreeNode {
		let siblings = roots;
		let node: TreeNode | undefined;
		for (let i = 0; i < segments.length; i++) {
			const path = segments.slice(0, i + 1).join('/');
			const key = path.toLocaleLowerCase();
			node = index.get(key);
			if (!node) {
				node = { segment: segments[i], path, children: [] };
				index.set(key, node);
				siblings.push(node);
			}
			siblings = node.children;
		}
		return node!;
	}

	for (const m of mailboxes) {
		if (!isTreeFolder(m, showHidden)) continue;
		const node = nodeAt(m.path.split('/'));
		node.folder ??= m;
	}
	for (const l of labels) {
		const node = nodeAt(l.name.split('/'));
		node.label ??= l;
	}
	sortTree(roots);
	return roots;
}

function sortTree(nodes: TreeNode[]): void {
	nodes.sort((a, b) => a.segment.localeCompare(b.segment, undefined, { sensitivity: 'base' }));
	for (const n of nodes) sortTree(n.children);
}

/** One row of a picker list. */
export interface PickerRow<T> {
	/** Unique within the list. */
	key: string;
	/** The last path segment in a tree, the whole path in a flat list. */
	text: string;
	/** The whole path; the row's accessible name. */
	path: string;
	depth: number;
	/** What choosing the row applies to; `null` rows only group the rows below them. */
	item: T | null;
}

/**
 * The tree depth-first as indented picker rows. `pick` gives each node its
 * item; a node without one stays as a group row while something below it
 * can be picked, and is dropped otherwise.
 */
export function treeRows<T>(
	nodes: readonly TreeNode[],
	pick: (node: TreeNode) => T | null,
	scope = '',
	depth = 0
): PickerRow<T>[] {
	return nodes.flatMap((node) => {
		const below = treeRows(node.children, pick, scope, depth + 1);
		const item = pick(node);
		if (item === null && below.length === 0) return [];
		const key = `${scope}${node.path.toLocaleLowerCase()}`;
		return [{ key, text: node.segment, path: node.path, depth, item }, ...below];
	});
}

/** A node with neither a folder nor a label: it expands, but has no link and no menu. */
export function isSynthetic(node: TreeNode): boolean {
	return !node.folder && !node.label;
}

/** `key` lies below `ancestor`, compared segment-wise on the casefolded keys. */
export function isDescendant(key: string, ancestor: string): boolean {
	return key.startsWith(`${ancestor}/`);
}

/** The label and its sub-labels, in name order after the label itself. */
export function labelCascade(label: LabelDto, labels: readonly LabelDto[]): LabelDto[] {
	const below = labels
		.filter((l) => isDescendant(l.key, label.key))
		.sort((a, b) => a.name.localeCompare(b.name));
	return [label, ...below];
}

/** The delete confirmation, listing every label the cascade removes. */
export function deleteConfirmText(
	label: LabelDto,
	labels: readonly LabelDto[]
): { question: string; detail: string } {
	const all = labelCascade(label, labels);
	const subs = all.length - 1;
	if (subs === 0) {
		return {
			question: `Delete label ${label.name}?`,
			detail: 'This removes it from all messages. Messages are not deleted.'
		};
	}
	return {
		question: `Delete label ${label.name} and ${subs} sub-label${subs === 1 ? '' : 's'}?`,
		detail: `This removes the labels from all messages in every account: ${all
			.map((l) => l.name)
			.join(', ')}. Messages are not deleted.`
	};
}

/** The toast after a delete, from the keys the server reports gone. */
export function deletedText(label: LabelDto, deleted: readonly string[]): string {
	const subs = deleted.filter((k) => k !== label.key).length;
	if (subs === 0) return `Deleted label “${label.name}”`;
	return `Deleted label “${label.name}” and ${subs} sub-label${subs === 1 ? '' : 's'}`;
}
