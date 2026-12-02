import type { IncomingMessage, ServerResponse } from 'node:http';
import type {
	AddressBookDto,
	AddressBookPatchDto,
	CarddavDiscoveryDto,
	CarddavSettingsDto,
	CarddavSettingsInputDto,
	ConfirmHostDto,
	ContactDto,
	ContactFieldDto,
	ContactImportDto,
	ContactPatchDto,
	ContactSuggestionDto,
	NewContactDto,
	OpDto,
	OpKindDto
} from '../../../packages/api-types/src/index.ts';
import { B_ME, ME, PEOPLE } from './fixture.ts';
import type { Change, WriteContext } from './write.ts';

/**
 * Mock of `/api/contacts/*`, `/api/addressbooks` and
 * `/api/accounts/{id}/carddav`: CardDAV address books whose contacts are
 * changed through queued contact ops, with the server's rules. Contacts
 * show as the real server shows them: the cached server copy under the
 * newest unsettled op (`pending`, `failed` or `conflict`); a new contact
 * has the negative id of its op until it lands.
 */

const T0 = 1_795_000_000;
const ACCOUNT = 1;
const EMAIL = /^[^\s@<>()[\]",;:]+@[^\s@<>()[\]",;:]+\.[^\s@<>()[\]",;:.]{2,}$/;
const TEXT = ['displayName', 'given', 'family', 'org', 'title', 'notes', 'birthday'] as const;
const LISTS = ['emails', 'phones', 'addresses'] as const;
/** How long a contact op waits before the "server" settles it. */
const OP_DELAY_MS = 300;

export const CARDDAV_HOST = 'dav.provider.example';
export const PERSONAL = '/dav/addressbooks/michel/personal/';
export const WORK = '/dav/addressbooks/michel/work/';
export const DIRECTORY = '/dav/addressbooks/michel/directory/';
/** What a conflicting edit on another device wrote to the server copy. */
export const ELSEWHERE_TITLE = 'Changed on another device';

/**
 * `configured`: one address book with four people; `books`: three books,
 * one of them read-only; `failing`: configured, the server fails to sync;
 * `no-books`: connected to a server without address books;
 * `unconfigured`: no address book connected yet.
 */
export type CarddavScenario = 'unconfigured' | 'configured' | 'books' | 'failing' | 'no-books';
/**
 * How the next contact op settles; `hold` waits for `/__mock/contact-ops
 * {release}`, `instant` lands before the write is answered.
 */
export type ContactOutcome = 'ok' | 'conflict' | 'failed' | 'hold' | 'instant';

const SEED: NewContactDto[] = [
	{
		given: 'Maya',
		family: 'Lindqvist',
		org: 'Lindqvist Studio',
		title: 'Designer',
		birthday: '--06-12',
		favorite: true,
		emails: [{ value: 'maya@lindqvist.studio', label: 'work' }],
		phones: [{ value: '+46 70 123 45 67', label: 'mobile' }],
		addresses: [{ value: 'Hornsgatan 12\n118 20 Stockholm', label: 'work' }]
	},
	{
		given: 'Jonas',
		family: 'Albrecht',
		org: 'Fieldnotes',
		emails: [{ value: 'jonas.albrecht@fieldnotes.io' }]
	},
	{ given: 'Priya', family: 'Raman', emails: [{ value: 'priya@ramanlabs.dev' }] },
	{ given: 'Elif', family: 'Demir', emails: [{ value: 'elif.demir@kayak-club.org' }] }
];
const WORK_SEED: NewContactDto = {
	given: 'Noor',
	family: 'Haddad',
	org: 'Fieldnotes',
	emails: [{ value: 'noor@fieldnotes.io' }]
};
const DIRECTORY_SEED: NewContactDto = {
	displayName: 'Front Desk',
	org: 'Tagmail HQ',
	emails: [{ value: 'frontdesk@tagmail.test' }]
};

interface ContactOp {
	dto: OpDto;
	accountId: number;
	href: string;
	uid: string;
	/** The contact the op writes; `null` for a delete. */
	data: ContactDto | null;
	planned: ContactOutcome;
	timer: ReturnType<typeof setTimeout> | null;
	/** What the write request answers, when fixed before the op settled. */
	answer?: { op: OpDto; contact: ContactDto | null };
}

/** The server's copies (what the cache holds), by id. */
let server = new Map<number, ContactDto>();
let nextId = 1;
let nextUid = 1;
let opSeq = 1;
/** Every op by id, settled ones too (op ids stay used). */
let ops = new Map<string, ContactOp>();
let outcome: ContactOutcome = 'ok';
let books: AddressBookDto[] = [];
let bookIds = 1;
let carddav = new Map<number, CarddavSettingsDto>();
/** Request bodies of `POST /api/contacts/import`, oldest first. */
let imports: string[] = [];
let puts: { accountId: number; body: CarddavSettingsInputDto }[] = [];
let confirms: ConfirmHostDto[] = [];
let bookPatches: AddressBookPatchDto[] = [];

const own = () => new Set([ME.email, B_ME.email]);
const key = (accountId: number, href: string, uid: string) => `${accountId}\n${href}\n${uid}`;
const keyOf = (c: Pick<ContactDto, 'accountId' | 'addressbookHref' | 'uid'>) =>
	key(c.accountId, c.addressbookHref, c.uid);

function nameOf(c: Omit<ContactDto, 'name'>): string {
	return (
		c.displayName ??
		([c.given, c.family].filter(Boolean).join(' ') || c.org || c.emails[0]?.value || '')
	);
}

function clean(fields: ContactFieldDto[] | undefined): ContactFieldDto[] {
	return (fields ?? [])
		.map((f) => ({ value: f.value.trim(), label: f.label?.trim() || null }))
		.filter((f) => f.value);
}

function build(
	id: number,
	place: { accountId: number; addressbookHref: string; uid: string },
	input: NewContactDto | ContactPatchDto,
	base?: ContactDto
): ContactDto {
	const c = {
		id,
		displayName: null,
		given: null,
		family: null,
		org: null,
		title: null,
		notes: null,
		birthday: null,
		favorite: false,
		emails: [],
		phones: [],
		addresses: [],
		createdAt: T0,
		updatedAt: T0,
		...base,
		...place,
		syncState: 'synced',
		opId: null
	} as Omit<ContactDto, 'name'> & { name?: string };
	for (const k of TEXT) {
		const value = input[k];
		if (value !== undefined) c[k] = value.trim() || null;
	}
	for (const k of LISTS) if (input[k] !== undefined) c[k] = clean(input[k]);
	if (input.favorite !== undefined) c.favorite = input.favorite;
	return { ...c, name: nameOf(c) };
}

/** Whether `a` and `b` hold the same fields. */
function sameData(a: ContactDto, b: ContactDto): boolean {
	return (
		TEXT.every((k) => a[k] === b[k]) &&
		LISTS.every((k) => JSON.stringify(a[k]) === JSON.stringify(b[k])) &&
		a.favorite === b.favorite
	);
}

/** Why the server would refuse `c`, with the field. */
function invalid(c: ContactDto): { field: string; message: string } | null {
	const bad = c.emails.find((e) => !EMAIL.test(e.value));
	if (bad) return { field: 'emails', message: `not an email address: ${bad.value}` };
	if (c.birthday && !/^(\d{4}|-)-\d{2}-\d{2}$/.test(c.birthday))
		return { field: 'birthday', message: 'not a date' };
	if (!c.name) return { field: 'displayName', message: 'a contact needs a name or an email' };
	return null;
}

const byName = (a: ContactDto, b: ContactDto) =>
	a.name.localeCompare(b.name, undefined, { sensitivity: 'base' }) || a.id - b.id;

const open = (op: ContactOp) => op.dto.status === 'pending';
const unsettled = (op: ContactOp) => op.dto.status === 'pending' || op.dto.status === 'failed';

function stateOf(op: ContactOp): ContactDto['syncState'] {
	if (open(op)) return 'pending';
	return op.dto.contact?.conflict ? 'conflict' : 'failed';
}

/** What the contacts list shows: server copies under their unsettled ops, then new contacts. */
function view(): ContactDto[] {
	const byKey = new Map<string, ContactOp[]>();
	for (const op of ops.values()) {
		if (!unsettled(op)) continue;
		const k = key(op.accountId, op.href, op.uid);
		byKey.set(k, [...(byKey.get(k) ?? []), op]);
	}
	const out: ContactDto[] = [];
	const cached = new Set<string>();
	for (const c of server.values()) {
		const k = keyOf(c);
		cached.add(k);
		const last = byKey.get(k)?.at(-1);
		if (!last) out.push(c);
		else if (!open(last)) out.push({ ...c, syncState: stateOf(last), opId: last.dto.opId });
		else if (last.data)
			out.push({ ...last.data, id: c.id, syncState: 'pending', opId: last.dto.opId });
	}
	for (const [k, list] of byKey) {
		if (cached.has(k)) continue;
		const first = list[0];
		const last = list[list.length - 1];
		if (open(last) && !last.data) continue;
		const writer = [...list].reverse().find((o) => o.data);
		if (!writer?.data) continue;
		out.push({
			...writer.data,
			id: -first.dto.seq,
			syncState: stateOf(last),
			opId: last.dto.opId
		});
	}
	return out.sort(byName);
}

const shownById = (id: number) => view().find((c) => c.id === id);

const configured = () =>
	[...carddav.values()].some((s) => s.confirmedHost !== null && s.status !== 'unconfigured');

function opChange(op: ContactOp, kind: 'upsert' | 'delete' = 'upsert'): Change {
	return {
		entity: 'contact_op',
		id: op.dto.seq,
		op: { kind },
		payload:
			kind === 'delete' ? { opId: op.dto.opId } : { ...op.dto, contact: { ...op.dto.contact! } }
	};
}

const bookChange = (b: AddressBookDto): Change => ({
	entity: 'address_book',
	id: b.id,
	op: { kind: 'upsert' },
	payload: { ...b }
});

/** Runs `change` and pushes what it did: the given changes, then the contacts that look different. */
function changing(ctx: WriteContext, change: () => Change[]): void {
	const before = new Map(view().map((c) => [c.id, JSON.stringify(c)]));
	const first = change();
	const after = view();
	const upserts: Change[] = [];
	for (const c of after) {
		if (before.get(c.id) !== JSON.stringify(c)) {
			upserts.push({ entity: 'contact', id: c.id, op: { kind: 'upsert' }, payload: c });
		}
	}
	const ids = new Set(after.map((c) => c.id));
	const deletes: Change[] = [...before.keys()]
		.filter((id) => !ids.has(id))
		.map((id) => ({ entity: 'contact', id, op: { kind: 'delete' }, payload: null }));
	ctx.push([...first, ...upserts, ...deletes]);
}

function cachedOf(op: ContactOp): ContactDto | undefined {
	return [...server.values()].find((c) => keyOf(c) === key(op.accountId, op.href, op.uid));
}

function settle(ctx: WriteContext, op: ContactOp, planned: ContactOutcome): void {
	op.timer = null;
	changing(ctx, () => {
		const cached = cachedOf(op);
		const info = op.dto.contact!;
		if (planned === 'conflict' && op.dto.kind === 'contact.update' && cached) {
			// Another device changed the same contact meanwhile.
			server.set(cached.id, { ...cached, title: ELSEWHERE_TITLE, updatedAt: cached.updatedAt + 1 });
			op.dto.status = 'failed';
			op.dto.error = 'the contact changed on the server (If-Match failed)';
			info.conflict = true;
			return [opChange(op)];
		}
		if (planned === 'failed' || planned === 'conflict') {
			op.dto.status = 'failed';
			op.dto.error = 'CardDAV PUT failed: 503 Service Unavailable';
			return [opChange(op)];
		}
		op.dto.status = 'done';
		op.dto.error = null;
		info.conflict = false;
		if (op.dto.kind === 'contact.delete') {
			if (cached) server.delete(cached.id);
		} else if (op.data) {
			const id = cached?.id ?? nextId++;
			server.set(id, {
				...op.data,
				id,
				createdAt: cached?.createdAt ?? T0,
				updatedAt: (cached?.updatedAt ?? T0) + 1
			});
		}
		return [opChange(op)];
	});
}

function run(ctx: WriteContext, op: ContactOp, planned: ContactOutcome): void {
	op.dto.status = 'pending';
	op.dto.error = null;
	op.dto.attempts++;
	op.planned = planned;
	if (planned === 'hold') return;
	op.timer = setTimeout(() => {
		if (ops.get(op.dto.opId) === op && open(op)) settle(ctx, op, planned);
	}, OP_DELAY_MS);
}

function queue(
	ctx: WriteContext,
	opId: string,
	kind: OpKindDto,
	place: { accountId: number; href: string; uid: string },
	data: ContactDto | null,
	name: string | null
): ContactOp {
	const op: ContactOp = {
		dto: {
			opId,
			seq: opSeq++,
			accountId: place.accountId,
			kind,
			status: 'pending',
			error: null,
			attempts: 0,
			threadIds: [],
			label: null,
			mailboxId: null,
			createdAt: Math.floor(Date.now() / 1000),
			domain: 'contact',
			calendar: null,
			contact: { addressbookHref: place.href, uid: place.uid, name, conflict: false }
		},
		...place,
		data,
		planned: 'ok',
		timer: null
	};
	ops.set(opId, op);
	const planned = outcome;
	outcome = 'ok';
	changing(ctx, () => {
		run(ctx, op, planned === 'instant' ? 'hold' : planned);
		return [opChange(op)];
	});
	if (planned === 'instant') {
		// The server answers with the queued copy, but the feed has it landed already.
		op.answer = structuredClone(written(op));
		settle(ctx, op, 'ok');
	}
	return op;
}

/** `{op, contact}` as the server answers a write. */
function written(op: ContactOp): { op: OpDto; contact: ContactDto | null } {
	if (op.answer) return op.answer;
	const contact =
		op.dto.kind === 'contact.delete'
			? null
			: (view().find((c) => keyOf(c) === key(op.accountId, op.href, op.uid)) ?? null);
	return { op: op.dto, contact };
}

export const hasContactOp = (opId: string): boolean => ops.has(opId);
export const contactOp = (opId: string): OpDto | undefined => ops.get(opId)?.dto;

export function contactOpList(status: string | null): OpDto[] {
	return [...ops.values()]
		.filter((o) => unsettled(o) && (!status || o.dto.status === status))
		.map((o) => o.dto);
}

export function retryContactOp(ctx: WriteContext, opId: string): OpDto {
	const op = ops.get(opId)!;
	if (op.dto.status === 'failed') {
		changing(ctx, () => {
			op.dto.contact!.conflict = false;
			run(ctx, op, 'ok');
			return [opChange(op)];
		});
	}
	return op.dto;
}

export function discardContactOp(ctx: WriteContext, opId: string): void {
	const op = ops.get(opId)!;
	if (op.timer) clearTimeout(op.timer);
	changing(ctx, () => {
		op.dto.status = 'done';
		return [opChange(op, 'delete')];
	});
}

/** Settles held ops as written. */
function release(ctx: WriteContext): void {
	for (const op of ops.values()) {
		if (open(op) && op.planned === 'hold') settle(ctx, op, 'ok');
	}
}

/** A word of the name or the address starts with `q`. */
function prefixed(name: string | null, email: string, q: string): boolean {
	const words = [...(name ?? '').toLowerCase().split(/\s+/), email.toLowerCase()];
	return words.some((w) => w.startsWith(q.toLowerCase()));
}

function suggest(q: string, limit: number): ContactSuggestionDto[] {
	const out: ContactSuggestionDto[] = [];
	const taken = new Set<string>();
	const list = view().sort((a, b) => Number(b.favorite) - Number(a.favorite));
	for (const c of list) {
		for (const e of c.emails) {
			if (!prefixed(c.name, e.value, q) || taken.has(e.value.toLowerCase())) continue;
			taken.add(e.value.toLowerCase());
			out.push({ name: c.name, email: e.value, contactId: c.id, source: 'contact' });
		}
	}
	for (const c of list) for (const e of c.emails) taken.add(e.value.toLowerCase());
	for (const p of PEOPLE) {
		if (taken.has(p.email) || own().has(p.email) || !prefixed(p.name, p.email, q)) continue;
		taken.add(p.email);
		out.push({ name: p.name, email: p.email, contactId: null, source: 'recent' });
	}
	return out.slice(0, limit);
}

function matches(c: ContactDto, q: string): boolean {
	const text = [c.name, c.org, ...c.emails.map((e) => e.value), ...c.phones.map((p) => p.value)]
		.join(' ')
		.toLowerCase();
	return text.includes(q.toLowerCase());
}

function unfold(vcf: string): string[] {
	return vcf
		.replace(/\r\n/g, '\n')
		.replace(/\n[ \t]/g, '')
		.split('\n');
}

const unescape = (v: string) => v.replace(/\\n/gi, '\n').replace(/\\([,;\\])/g, '$1');

/** The few vCard properties the mock reads. */
function parseCards(vcf: string): (NewContactDto & { uid?: string })[] {
	const cards: (NewContactDto & { uid?: string })[] = [];
	let card: (NewContactDto & { uid?: string }) | null = null;
	for (const line of unfold(vcf)) {
		const m = /^([^:;]+)((?:;[^:]*)?):(.*)$/.exec(line.trim());
		if (!m) continue;
		const prop = m[1].toUpperCase();
		const label = /TYPE=([^;:,]+)/i.exec(m[2])?.[1]?.toLowerCase() ?? null;
		const value = m[3];
		if (prop === 'BEGIN') card = {};
		else if (prop === 'END' && card) {
			cards.push(card);
			card = null;
		} else if (!card) continue;
		else if (prop === 'FN') card.displayName = unescape(value);
		else if (prop === 'N') {
			const [family, given] = value.split(';').map(unescape);
			if (family) card.family = family;
			if (given) card.given = given;
		} else if (prop === 'EMAIL') card.emails = [...(card.emails ?? []), { value, label }];
		else if (prop === 'TEL') card.phones = [...(card.phones ?? []), { value, label }];
		else if (prop === 'ORG') card.org = unescape(value.split(';')[0]);
		else if (prop === 'TITLE') card.title = unescape(value);
		else if (prop === 'NOTE') card.notes = unescape(value);
		else if (prop === 'BDAY') card.birthday = value;
		else if (prop === 'UID') card.uid = value;
	}
	return cards;
}

const escape = (v: string) => v.replace(/[\\,;]/g, '\\$&').replace(/\n/g, '\\n');

function exportCards(): string {
	return view()
		.map((c) =>
			[
				'BEGIN:VCARD',
				'VERSION:3.0',
				`UID:${c.uid}`,
				`FN:${escape(c.name)}`,
				`N:${escape(c.family ?? '')};${escape(c.given ?? '')};;;`,
				...(c.org ? [`ORG:${escape(c.org)}`] : []),
				...(c.title ? [`TITLE:${escape(c.title)}`] : []),
				...c.emails.map((e) => `EMAIL${e.label ? `;TYPE=${e.label}` : ''}:${e.value}`),
				...c.phones.map((p) => `TEL${p.label ? `;TYPE=${p.label}` : ''}:${p.value}`),
				...(c.birthday ? [`BDAY:${c.birthday}`] : []),
				...(c.notes ? [`NOTE:${escape(c.notes)}`] : []),
				'END:VCARD'
			].join('\r\n')
		)
		.join('\r\n');
}

function blankSettings(): CarddavSettingsDto {
	return {
		url: null,
		username: null,
		hasPassword: false,
		allowInsecure: false,
		defaultAddressbookHref: null,
		confirmedHost: null,
		status: 'unconfigured',
		lastError: null
	};
}

function settingsOf(accountId: number): CarddavSettingsDto {
	let s = carddav.get(accountId);
	if (!s) {
		s = blankSettings();
		carddav.set(accountId, s);
	}
	return s;
}

const book = (
	href: string,
	displayName: string,
	extra: Partial<AddressBookDto> = {}
): AddressBookDto => ({
	id: bookIds++,
	accountId: ACCOUNT,
	href,
	displayName,
	visible: true,
	sort: null,
	writable: true,
	isDefault: false,
	...extra
});

/** What discovery finds on the account's server, and the people already in it. */
function serverBooks(scenario: CarddavScenario): void {
	books = [book(PERSONAL, 'Personal', { isDefault: true })];
	if (scenario === 'books') {
		books.push(book(WORK, 'Work'), book(DIRECTORY, 'Company directory', { writable: false }));
	}
	const seed: [NewContactDto, string][] = SEED.map((s) => [s, PERSONAL]);
	if (scenario === 'books') seed.push([WORK_SEED, WORK], [DIRECTORY_SEED, DIRECTORY]);
	for (const [input, href] of seed) {
		const id = nextId++;
		const place = { accountId: ACCOUNT, addressbookHref: href, uid: `mock-contact-${nextUid++}` };
		server.set(id, build(id, place, input));
	}
}

export function resetContacts(scenario: CarddavScenario = 'configured', seed = true): void {
	for (const op of ops.values()) if (op.timer) clearTimeout(op.timer);
	server = new Map();
	ops = new Map();
	nextId = 1;
	nextUid = 1;
	opSeq = 1;
	outcome = 'ok';
	books = [];
	bookIds = 1;
	imports = [];
	puts = [];
	confirms = [];
	bookPatches = [];
	carddav = new Map([[ACCOUNT, blankSettings()]]);
	if (scenario === 'unconfigured') return;
	carddav.set(ACCOUNT, {
		...blankSettings(),
		defaultAddressbookHref: PERSONAL,
		confirmedHost: CARDDAV_HOST,
		status: scenario === 'failing' ? 'error' : 'ok',
		lastError: scenario === 'failing' ? 'PROPFIND failed: 401 Unauthorized' : null
	});
	if (scenario === 'no-books') return;
	serverBooks(scenario);
	if (!seed) {
		server = new Map();
		nextId = 1;
		nextUid = 1;
	}
}
resetContacts();

function discovery(accountId: number): CarddavDiscoveryDto {
	const s = settingsOf(accountId);
	return {
		status: s.status,
		host: s.confirmedHost ?? CARDDAV_HOST,
		url: s.url,
		addressbooks: books.filter((b) => b.accountId === accountId),
		error: null
	};
}

function invalidInput(input: CarddavSettingsInputDto, accountId: number): [string, string] | null {
	const s = settingsOf(accountId);
	const url = input.url?.trim() || null;
	const username = input.username?.trim() || null;
	if (url) {
		if (/^https?:\/\/[^/]*@/.test(url)) return ['url', 'the URL must not contain a login'];
		if (url.startsWith('http://') && !input.allowInsecure) {
			return ['url', 'http needs the unencrypted connection to be allowed'];
		}
	}
	if (!username && input.password) return ['username', 'a password needs a username'];
	const sameLogin = s.hasPassword && s.username === username && s.url === url;
	if (username && !input.password && !sameLogin) {
		return ['password', 'enter the password for a new username or server'];
	}
	return null;
}

async function carddavApi(
	req: IncomingMessage,
	res: ServerResponse,
	url: URL,
	ctx: WriteContext
): Promise<boolean> {
	const method = req.method ?? 'GET';
	const json = async <T>() => JSON.parse((await ctx.readBody(req)).toString('utf8') || '{}') as T;
	if (url.pathname === '/api/addressbooks') {
		if (method === 'GET') {
			ctx.send(res, 200, { addressbooks: books });
			return true;
		}
		if (method !== 'PATCH') return false;
		const patch = await json<AddressBookPatchDto>();
		const target = books.find((b) => b.accountId === patch.accountId && b.href === patch.href);
		if (!target) {
			ctx.send(res, 422, { error: 'invalid', field: 'href', message: 'no such address book' });
			return true;
		}
		bookPatches.push(patch);
		const changed: Change[] = [];
		if (patch.visible !== undefined) target.visible = patch.visible;
		if (patch.sort !== undefined) target.sort = patch.sort;
		if (patch.default) {
			if (!target.writable) {
				ctx.send(res, 422, { error: 'invalid', field: 'href', message: 'read-only address book' });
				return true;
			}
			for (const b of books) {
				if (b.accountId !== target.accountId || b === target || !b.isDefault) continue;
				b.isDefault = false;
				changed.push(bookChange(b));
			}
			target.isDefault = true;
			settingsOf(target.accountId).defaultAddressbookHref = target.href;
		}
		changed.push(bookChange(target));
		ctx.push(changed);
		ctx.send(res, 200, target);
		return true;
	}

	const dav = /^\/api\/accounts\/(\d+)\/carddav(?:\/(discover|confirm-host))?$/.exec(url.pathname);
	if (!dav) return false;
	const accountId = Number(dav[1]);
	const action = dav[2];
	if (!action && method === 'GET') ctx.send(res, 200, settingsOf(accountId));
	else if (!action && method === 'PUT') {
		const input = await json<CarddavSettingsInputDto>();
		const problem = invalidInput(input, accountId);
		if (problem) {
			ctx.send(res, 422, { error: 'invalid', message: problem[1], field: problem[0] });
			return true;
		}
		puts.push({ accountId, body: input });
		const s = settingsOf(accountId);
		const url = input.url ?? null;
		const username = input.username ?? null;
		const keepsPassword = username === s.username && url === s.url;
		carddav.set(accountId, {
			...s,
			url,
			username,
			hasPassword: username !== null && (input.password ? true : keepsPassword && s.hasPassword),
			allowInsecure: input.allowInsecure,
			defaultAddressbookHref: input.defaultAddressbookHref ?? null
		});
		ctx.send(res, 200, settingsOf(accountId));
	} else if (action === 'discover' && method === 'POST') {
		const s = settingsOf(accountId);
		carddav.set(accountId, { ...s, status: s.confirmedHost ? 'ok' : 'needs_confirmation' });
		ctx.send(res, 200, discovery(accountId));
	} else if (action === 'confirm-host' && method === 'POST') {
		const { host } = await json<Partial<ConfirmHostDto>>();
		if (typeof host !== 'string' || host === '') {
			ctx.error(res, 400, 'bad_request', 'a host is required');
			return true;
		}
		if (host !== CARDDAV_HOST) {
			ctx.error(res, 422, 'invalid', 'that is not the host discovery asked about');
			return true;
		}
		confirms.push({ host });
		const s = settingsOf(accountId);
		carddav.set(accountId, {
			...s,
			confirmedHost: CARDDAV_HOST,
			status: 'ok',
			defaultAddressbookHref: PERSONAL
		});
		if (accountId === ACCOUNT && books.length === 0) {
			// The first sync brings the address book and the people already in it.
			changing(ctx, () => {
				serverBooks('configured');
				return books.map(bookChange);
			});
		}
		ctx.send(res, 200, discovery(accountId));
	} else return false;
	return true;
}

/** The book a new contact goes to, as the server picks it, or the error answer. */
function targetBook(
	accountId: number | undefined,
	href: string | undefined
): AddressBookDto | [number, string, string, string?] {
	if (href !== undefined) {
		if (accountId === undefined)
			return [422, 'invalid', 'give accountId with addressbookHref', 'accountId'];
		const found = books.find((b) => b.accountId === accountId && b.href === href && b.writable);
		return found ?? [422, 'invalid', 'no writable address book of the account', 'addressbookHref'];
	}
	const writable = books.filter(
		(b) => b.writable && (accountId === undefined || b.accountId === accountId)
	);
	return (
		writable.find((b) => b.isDefault) ??
		writable[0] ?? [
			409,
			'no_addressbook',
			'no writable address book; connect an address book first'
		]
	);
}

export async function contactsApi(
	req: IncomingMessage,
	res: ServerResponse,
	url: URL,
	ctx: WriteContext
): Promise<boolean> {
	if (await carddavApi(req, res, url, ctx)) return true;
	const method = req.method ?? 'GET';
	const path = url.pathname;
	if (path !== '/api/contacts' && !path.startsWith('/api/contacts/')) return false;
	const json = async <T>() => JSON.parse((await ctx.readBody(req)).toString('utf8') || '{}') as T;
	const ok = (status: number, body: unknown) => {
		ctx.send(res, status, body);
		return true;
	};
	const fail = (status: number, error: string, message: string, field?: string) =>
		ok(status, { error, message, ...(field ? { field } : {}) });
	const refuse = (problem: { field: string; message: string }) =>
		fail(422, 'invalid', problem.message, problem.field);

	if (path === '/api/contacts' && method === 'GET') {
		const q = url.searchParams.get('q')?.trim() ?? '';
		return ok(200, {
			contacts: view().filter((c) => !q || matches(c, q)),
			configured: configured()
		});
	}
	if (path === '/api/contacts' && method === 'POST') {
		const { opId, accountId, addressbookHref, ...input } = await json<NewContactDto>();
		const seen = opId ? ops.get(opId) : undefined;
		if (seen) return ok(200, written(seen));
		const target = targetBook(accountId, addressbookHref);
		if (Array.isArray(target)) return fail(...target);
		const uid = `mock-contact-${nextUid}`;
		const place = { accountId: target.accountId, addressbookHref: target.href, uid };
		const c = build(0, place, input);
		const problem = invalid(c);
		if (problem) return refuse(problem);
		nextUid++;
		const op = queue(
			ctx,
			opId ?? `contact-${uid}`,
			'contact.create',
			{ accountId: target.accountId, href: target.href, uid },
			c,
			c.name
		);
		return ok(202, written(op));
	}
	if (path === '/api/contacts/suggest' && method === 'GET') {
		const q = url.searchParams.get('q')?.trim() ?? '';
		const limit = Number(url.searchParams.get('limit') ?? 8);
		return ok(200, { suggestions: q ? suggest(q, limit) : [] });
	}
	if (path === '/api/contacts/import' && method === 'POST') {
		const { vcf, accountId, addressbookHref } = await json<Partial<ContactImportDto>>();
		if (typeof vcf !== 'string' || !/BEGIN:VCARD/i.test(vcf))
			return refuse({ field: 'vcf', message: 'not a vCard file' });
		const target = targetBook(accountId, addressbookHref);
		if (Array.isArray(target)) return fail(...target);
		imports.push(vcf);
		const result = { created: 0, updated: 0, skipped: 0, queued: 0 };
		for (const card of parseCards(vcf)) {
			const { uid, ...input } = card;
			const emails = new Set((input.emails ?? []).map((e) => e.value.toLowerCase()));
			const shown = view();
			const match =
				shown.find((c) => uid && c.uid === uid) ??
				shown.find((c) => c.emails.some((e) => emails.has(e.value.toLowerCase())));
			const place = match
				? { accountId: match.accountId, addressbookHref: match.addressbookHref, uid: match.uid }
				: {
						accountId: target.accountId,
						addressbookHref: target.href,
						uid: uid ?? `mock-contact-${nextUid}`
					};
			const c = build(0, place, input, match);
			if (invalid(c) || (match && sameData(c, match))) {
				result.skipped++;
				continue;
			}
			if (!match && !uid) nextUid++;
			const where = { accountId: place.accountId, href: place.addressbookHref, uid: place.uid };
			queue(ctx, `import-${opSeq}`, match ? 'contact.update' : 'contact.create', where, c, c.name);
			if (match) result.updated++;
			else result.created++;
			result.queued++;
		}
		return ok(200, result);
	}
	if (path === '/api/contacts/export' && method === 'GET') {
		res.writeHead(200, {
			'content-type': 'text/vcard; charset=utf-8',
			'content-disposition': 'attachment; filename="tagmail-contacts.vcf"',
			'cache-control': 'no-store',
			'x-content-type-options': 'nosniff'
		});
		res.end(exportCards());
		return true;
	}
	const m = /^\/api\/contacts\/(-?\d+)$/.exec(path);
	if (!m) return false;
	const id = Number(m[1]);
	const shown = shownById(id);
	if (method === 'GET') {
		return shown ? ok(200, shown) : fail(404, 'not_found', 'no such contact');
	}
	const opId = method === 'DELETE' ? (url.searchParams.get('opId') ?? undefined) : undefined;
	const body: ContactPatchDto = method === 'PATCH' ? await json<ContactPatchDto>() : {};
	const replay = method === 'PATCH' ? body.opId : opId;
	const seen = replay ? ops.get(replay) : undefined;
	if (seen) return ok(200, written(seen));
	if (id < 0 && shown) {
		return fail(409, 'pending', 'the contact is not on the server yet; try again when it is saved');
	}
	const cached = server.get(id);
	if (!cached || !shown) return fail(404, 'not_found', 'no such contact');
	const where = { accountId: cached.accountId, href: cached.addressbookHref, uid: cached.uid };
	if (method === 'PATCH') {
		const { opId: patchOp, ...change } = body;
		const place = {
			accountId: cached.accountId,
			addressbookHref: cached.addressbookHref,
			uid: cached.uid
		};
		const c = build(0, place, change, shown);
		const problem = invalid(c);
		if (problem) return refuse(problem);
		const op = queue(ctx, patchOp ?? `edit-${opSeq}`, 'contact.update', where, c, c.name);
		return ok(202, written(op));
	}
	if (method === 'DELETE') {
		const op = queue(ctx, opId ?? `delete-${opSeq}`, 'contact.delete', where, null, shown.name);
		return ok(202, written(op));
	}
	return false;
}

/**
 * Test hooks. `POST /__mock/contacts {empty?}` resets the configured
 * scenario (without people when `empty`); `POST /__mock/carddav
 * {scenario}` resets to a scenario; `POST /__mock/contact-ops
 * {outcome?, release?}` plans how the next op settles or settles held
 * ops; `GET /__mock/contacts` reads the server copies and what the app
 * sent.
 */
export async function contactsMock(
	req: IncomingMessage,
	res: ServerResponse,
	url: URL,
	ctx: WriteContext
): Promise<boolean> {
	const body = async <T>() => JSON.parse((await ctx.readBody(req)).toString('utf8') || '{}') as T;
	if (url.pathname === '/__mock/carddav' && req.method === 'POST') {
		const { scenario } = await body<{ scenario?: CarddavScenario }>();
		resetContacts(scenario ?? 'configured');
		ctx.send(res, 204, '');
		return true;
	}
	if (url.pathname === '/__mock/contact-ops' && req.method === 'POST') {
		const b = await body<{ outcome?: ContactOutcome; release?: boolean }>();
		if (b.outcome) outcome = b.outcome;
		if (b.release) release(ctx);
		ctx.send(res, 204, '');
		return true;
	}
	if (url.pathname !== '/__mock/contacts') return false;
	if (req.method === 'POST') {
		const b = await body<{ empty?: boolean }>();
		resetContacts('configured', !b.empty);
		ctx.send(res, 204, '');
		return true;
	}
	ctx.send(res, 200, {
		contacts: [...server.values()].sort(byName),
		imports,
		ops: [...ops.values()].map((o) => o.dto),
		settings: Object.fromEntries(carddav),
		books,
		puts,
		confirms,
		bookPatches
	});
	return true;
}
