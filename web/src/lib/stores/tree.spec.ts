import type { LabelDto, MailboxDto } from '@tagmail/api-types';
import { describe, expect, it } from 'vitest';
import { Api } from '../transport/api';
import { NavStore } from './nav.svelte';
import {
	buildTree,
	deleteConfirmText,
	deletedText,
	isDescendant,
	isSynthetic,
	treeRows,
	type TreeNode
} from './tree';

function box(id: number, name: string, extra: Partial<MailboxDto> = {}): MailboxDto {
	return {
		id,
		accountId: 1,
		name,
		delimiter: '.',
		specialUse: null,
		path: name.replace(/^INBOX\./, '').replaceAll('.', '/'),
		hidden: false,
		role: null,
		messages: 0,
		unread: 0,
		...extra
	};
}

function label(name: string): LabelDto {
	return { key: name.toLowerCase(), name, color: null, accountIds: [1] };
}

/** `segment` per node, children indented by two spaces, with the row kinds. */
function outline(nodes: TreeNode[], depth = 0): string[] {
	return nodes.flatMap((n) => {
		const kinds = [n.folder && 'folder', n.label && 'label'].filter(Boolean).join('+');
		return [
			`${'  '.repeat(depth)}${n.segment} [${kinds || 'synthetic'}]`,
			...outline(n.children, depth + 1)
		];
	});
}

function count(nodes: TreeNode[], pick: (n: TreeNode) => boolean): number {
	return nodes.reduce((sum, n) => sum + (pick(n) ? 1 : 0) + count(n.children, pick), 0);
}

describe('buildTree', () => {
	it('nests labels by `/` and makes a missing parent synthetic', () => {
		const tree = buildTree({
			mailboxes: [],
			labels: [label('Work'), label('Work/2026'), label('Home/Kids')],
			showHidden: false
		});
		expect(outline(tree)).toEqual([
			'Home [synthetic]',
			'  Kids [label]',
			'Work [label]',
			'  2026 [label]'
		]);
		const home = tree[0];
		expect(isSynthetic(home)).toBe(true);
		expect(home.folder).toBeUndefined();
		expect(home.label).toBeUndefined();
		expect(home.path).toBe('Home');
		expect(home.children[0].path).toBe('Home/Kids');
		expect(isSynthetic(tree[1])).toBe(false);
	});

	it('merges paths case-insensitively across folders and labels', () => {
		const tree = buildTree({
			mailboxes: [box(21, 'INBOX.Projects.Foo'), box(22, 'INBOX.Projects.Bar')],
			labels: [label('projects/Baz'), label('WORK/a'), label('work/b')],
			showHidden: false
		});
		expect(outline(tree)).toEqual([
			'Projects [synthetic]',
			'  Bar [folder]',
			'  Baz [label]',
			'  Foo [folder]',
			'WORK [synthetic]',
			'  a [label]',
			'  b [label]'
		]);
	});

	it('gives a folder and a label at the same path two rows on one node', () => {
		const tree = buildTree({
			mailboxes: [box(6, 'Projects', { delimiter: '/', path: 'Projects' })],
			labels: [label('Projects'), label('Projects/Q1')],
			showHidden: false
		});
		expect(outline(tree)).toEqual(['Projects [folder+label]', '  Q1 [label]']);
		expect(tree[0].folder?.id).toBe(6);
		expect(tree[0].label?.key).toBe('projects');
	});

	it('never renders a folder twice, even with a label of the same key', () => {
		// The dormant cache `kind='folder'` rows never reach the client as labels;
		// a keyword label sharing the key still only adds a label row.
		const mailboxes = [box(6, 'Projects', { delimiter: '/', path: 'Projects' })];
		const tree = buildTree({ mailboxes, labels: [label('projects')], showHidden: false });
		expect(count(tree, (n) => !!n.folder)).toBe(1);
		expect(count(tree, (n) => !!n.label)).toBe(1);
	});

	it('leaves hidden folders out unless they are shown', () => {
		const mailboxes = [box(23, 'INBOX.Templates', { hidden: true }), box(21, 'INBOX.Foo')];
		expect(outline(buildTree({ mailboxes, labels: [], showHidden: false }))).toEqual([
			'Foo [folder]'
		]);
		expect(outline(buildTree({ mailboxes, labels: [], showHidden: true }))).toEqual([
			'Foo [folder]',
			'Templates [folder]'
		]);
	});

	it('keeps every mailbox with a role out, special-use or not', () => {
		const mailboxes = [
			box(1, 'INBOX', { role: 'inbox', path: 'INBOX' }),
			box(4, 'INBOX.Trash', { role: 'trash' }),
			box(2, 'INBOX.Sent', { role: 'sent' }),
			box(21, 'INBOX.Projects.Foo')
		];
		expect(outline(buildTree({ mailboxes, labels: [], showHidden: true }))).toEqual([
			'Projects [synthetic]',
			'  Foo [folder]'
		]);
	});
});

describe('NavStore folders', () => {
	const nav = (showHidden: boolean) =>
		new NavStore(
			new Api({ request: () => Promise.reject(new Error('unused')), events: () => () => {} }),
			() => showHidden
		);

	it('treats a role:trash INBOX.Trash without special-use as Trash, not a folder', () => {
		const store = nav(false);
		store.mailboxes = [
			box(1, 'INBOX', { role: 'inbox', path: 'INBOX' }),
			box(4, 'INBOX.Trash', { role: 'trash' }),
			box(21, 'INBOX.Projects.Foo'),
			box(23, 'INBOX.Templates', { hidden: true })
		];
		expect(store.folders.map((m) => m.name)).toEqual(['INBOX.Projects.Foo']);
		expect(store.specials.map((m) => m.name)).toEqual(['INBOX.Trash']);
		expect(store.mailboxName(4)).toBe('Trash');
		expect(store.mailboxName(21)).toBe('Projects/Foo');
		expect(store.mailboxName(1)).toBe('Inbox');
		expect(outline(store.tree)).toEqual(['Projects [synthetic]', '  Foo [folder]']);
	});

	it('shows hidden folders when the setting is on', () => {
		const store = nav(true);
		store.mailboxes = [box(23, 'INBOX.Templates', { hidden: true })];
		expect(store.folders.map((m) => m.path)).toEqual(['Templates']);
		expect(outline(store.treeOf(1))).toEqual(['Templates [folder]']);
		expect(store.treeOf(2)).toEqual([]);
	});
});

describe('label delete confirmation', () => {
	const labels = [
		label('Work'),
		label('Work/2026/Q1'),
		label('Work/2026'),
		label('Workshop'),
		label('Home')
	];

	it('lists the label and every sub-label for a parent', () => {
		const text = deleteConfirmText(labels[0], labels);
		expect(`${text.question} ${text.detail}`).toBe(
			'Delete label Work and 2 sub-labels? This removes the labels from all messages in every account: Work, Work/2026, Work/2026/Q1. Messages are not deleted.'
		);
	});

	it('uses the short text for a leaf', () => {
		const text = deleteConfirmText(labels[4], labels);
		expect(`${text.question} ${text.detail}`).toBe(
			'Delete label Home? This removes it from all messages. Messages are not deleted.'
		);
		// `Workshop` is no sub-label of `Work`.
		expect(isDescendant('workshop', 'work')).toBe(false);
		expect(deleteConfirmText(labels[3], labels).question).toBe('Delete label Workshop?');
	});

	it('names one sub-label in the singular and toasts from the deleted keys', () => {
		const two = [label('Work'), label('Work/2026')];
		expect(deleteConfirmText(two[0], two).question).toBe('Delete label Work and 1 sub-label?');
		expect(deletedText(two[0], ['work', 'work/2026'])).toBe('Deleted label “Work” and 1 sub-label');
		expect(deletedText(two[0], ['work'])).toBe('Deleted label “Work”');
	});
});

describe('treeRows', () => {
	const tree = buildTree({
		mailboxes: [box(21, 'INBOX.Projects.Foo'), box(22, 'INBOX.Projects.Bar'), box(24, 'INBOX.Old')],
		labels: [],
		showHidden: false
	});
	const rows = (pick: (n: TreeNode) => MailboxDto | null) =>
		treeRows(tree, pick, 'a1:').map((r) => `${r.depth} ${r.text} ${r.item?.id ?? '-'} ${r.key}`);

	it('lists the tree depth-first, indented, with group rows for synthetic parents', () => {
		expect(rows((n) => n.folder ?? null)).toEqual([
			'0 Old 24 a1:old',
			'0 Projects - a1:projects',
			'1 Bar 22 a1:projects/bar',
			'1 Foo 21 a1:projects/foo'
		]);
		expect(treeRows(tree, (n) => n.folder ?? null)[3].path).toBe('Projects/Foo');
	});

	it('drops a group row once nothing below it can be picked', () => {
		const only = (id: number) => (n: TreeNode) => (n.folder?.id === id ? n.folder : null);
		expect(rows(only(24))).toEqual(['0 Old 24 a1:old']);
		expect(rows(only(21))).toEqual(['0 Projects - a1:projects', '1 Foo 21 a1:projects/foo']);
	});
});
