import type {
	AddressBookDto,
	AddressBookPatchDto,
	AddressDto,
	ChangesDto,
	ContactDto,
	ContactPatchDto,
	ContactWriteDto,
	NewContactDto,
	OpDto
} from '@tagmail/api-types';
import { bookKey, compareContacts, defaultBook, sameContact } from '../contacts/contacts';
import { ApiError, type Api } from '../transport';

const RETRY_MS = 30_000;
const NOT_FOUND = 404;
const CONFLICT = 409;
/** How long an edit of a contact that is still being saved waits for its real id. */
const SAVED_WAIT_MS = 20_000;
/** Network failures are re-sent with the same op id, at most this often. */
const MAX_RESENDS = 2;

/** A delete held back while its toast offers Undo. */
interface HeldDelete {
	contact: ContactDto;
	timer: ReturnType<typeof setTimeout>;
	onfail: (e: unknown) => void;
}

export interface ContactsHost {
	/** Every op a write queued, so the unsynced panel follows it at once. */
	onOp?: (op: OpDto) => void;
	uuid?: () => string;
	/** How long an edit of a contact that is still being saved waits for its real id. */
	savedWaitMs?: number;
	resendDelayMs?: number;
}

/** Thrown when a contact that is still being saved does not reach the server in time. */
export class NotSavedYet extends Error {
	constructor() {
		super("This contact isn't on your server yet. Try again in a moment.");
	}
}

/**
 * The address books and their contacts, loaded on first use. The server
 * holds the truth: writes are queued there and come back as contacts that
 * show `pending` until the CardDAV server has them. Names in mail and
 * calendar come from here, so it also answers "who is this address?"
 * without a request.
 */
export class ContactsStore {
	/** Every address book's contacts, hidden ones included, sorted by name. */
	contacts = $state.raw<ContactDto[]>([]);
	books = $state.raw<AddressBookDto[]>([]);
	/** Some account has a CardDAV address book home. */
	configured = $state(false);
	loaded = $state(false);
	error = $state<unknown>(null);
	/** Bumped when a new contact gets its server id; read it to follow `realId`. */
	#renames = $state(0);

	readonly #api: Api;
	readonly #host: ContactsHost;
	/** Bumped by every load and by `clear()`; an older load's answer is dropped. */
	#generation = 0;
	#loading: Promise<void> | null = null;

	/** A load is on its way. */
	get loading(): boolean {
		return this.#loading !== null;
	}
	/** Change pages that arrived while a load ran; applied on top of its answer. */
	#buffered: ChangesDto[] | null = null;
	#failedAt = -Infinity;
	/** The latest write per contact; feed echoes from before its answer must not undo it. */
	readonly #editing = new Map<number, number>();
	/** The newest feed copy of a contact whose write was in flight; `null`: deleted. */
	readonly #deferred = new Map<number, ContactDto | null>();
	/** Contact ops the feed reported done or discarded (bounded). */
	readonly #settledOps = new Set<string>();
	/** New contacts' negative ids the feed removed (landed or discarded). */
	readonly #goneNew = new Set<number>();
	#edits = 0;
	readonly #held = new Map<number, HeldDelete>();
	/** A new contact's negative id → the id it got once it landed. */
	readonly #renamed = new Map<number, number>();
	readonly #waiting = new Map<number, Set<(id: number | null) => void>>();

	readonly #byEmail = $derived.by(() => {
		const map = new Map<string, ContactDto>();
		for (const c of this.contacts) {
			for (const e of c.emails) {
				const key = e.value.toLowerCase();
				if (!map.has(key)) map.set(key, c);
			}
		}
		return map;
	});
	readonly #bookByKey = $derived(new Map(this.books.map((b) => [bookKey(b), b])));
	/** The contacts of visible address books. */
	readonly shown = $derived(
		this.contacts.filter((c) => this.#bookByKey.get(bookKey(c))?.visible ?? true)
	);
	readonly writableBooks = $derived(this.books.filter((b) => b.writable));
	/** Where a new contact goes unless the person picks another book. */
	readonly defaultBook = $derived(defaultBook(this.books));
	readonly #counts = $derived.by(() => {
		const counts = new Map<string, number>();
		for (const c of this.contacts) counts.set(bookKey(c), (counts.get(bookKey(c)) ?? 0) + 1);
		return counts;
	});

	constructor(api: Api, host: ContactsHost = {}) {
		this.#api = api;
		this.#host = host;
		if (typeof window !== 'undefined') {
			window.addEventListener('pagehide', () => {
				for (const id of [...this.#held.keys()]) void this.#commitDelete(id, true);
			});
		}
	}

	/** Loads unless loaded; joins a load that is running. */
	ensure(): Promise<void> {
		return this.loaded ? Promise.resolve() : this.load();
	}

	/**
	 * Fetches the contacts and address books again (joining a running fetch).
	 * `fresh`: a running fetch may predate the caller's need, so fetch again after it.
	 */
	load(fresh = false): Promise<void> {
		if (fresh && this.#loading) return this.#loading.catch(() => undefined).then(() => this.load());
		if (this.#loading) return this.#loading;
		const generation = ++this.#generation;
		this.#buffered = [];
		const run = Promise.all([this.#api.contacts(), this.#api.addressBooks()]).then(
			([list, books]) => {
				if (generation !== this.#generation) return;
				// New contacts that landed meanwhile now have their server id.
				const before = [...this.contacts, ...[...this.#held.values()].map((h) => h.contact)];
				let renamed = false;
				for (const old of before) {
					if (old.id > 0 || this.#renamed.has(old.id)) continue;
					const landed = list.contacts.find((c) => c.id > 0 && sameContact(c, old));
					if (landed) renamed = this.#rename(old.id, landed.id) || renamed;
				}
				if (renamed) this.#renames++;
				this.contacts = list.contacts.filter((c) => !this.#held.has(c.id)).sort(compareContacts);
				this.books = books;
				this.configured = list.configured;
				this.loaded = true;
				this.error = null;
				const pages = this.#buffered ?? [];
				this.#buffered = null;
				this.#loading = null;
				for (const page of pages) this.changes(page);
			},
			(e: unknown) => {
				if (generation !== this.#generation) return;
				this.#buffered = null;
				this.#loading = null;
				this.error = e;
				this.#failedAt = Date.now();
				throw e;
			}
		);
		this.#loading = run;
		return run;
	}

	/** After logout: forgets everything and drops answers still on their way. */
	clear(): void {
		this.#generation++;
		this.#loading = null;
		this.#buffered = null;
		for (const held of this.#held.values()) clearTimeout(held.timer);
		this.#held.clear();
		this.#editing.clear();
		this.#deferred.clear();
		this.#settledOps.clear();
		this.#goneNew.clear();
		this.#renamed.clear();
		for (const waiters of this.#waiting.values()) for (const done of waiters) done(null);
		this.#waiting.clear();
		this.contacts = [];
		this.books = [];
		this.configured = false;
		this.loaded = false;
		this.error = null;
	}

	get(id: number): ContactDto | undefined {
		return this.contacts.find((c) => c.id === id);
	}

	/** The id a new contact got on the server, once it has one; `id` itself otherwise. */
	realId(id: number): number {
		void this.#renames;
		return this.#renamed.get(id) ?? id;
	}

	book(c: Pick<ContactDto, 'accountId' | 'addressbookHref'>): AddressBookDto | undefined {
		return this.#bookByKey.get(bookKey(c));
	}

	/** How many contacts an address book holds (hidden or not). */
	count(b: Pick<AddressBookDto, 'accountId' | 'href'>): number {
		return this.#counts.get(bookKey(b)) ?? 0;
	}

	booksOf(accountId: number): AddressBookDto[] {
		return this.books.filter((b) => b.accountId === accountId);
	}

	/** Whether the contact's address book takes writes (unknown books are assumed to). */
	writable(c: Pick<ContactDto, 'accountId' | 'addressbookHref'>): boolean {
		return this.book(c)?.writable ?? true;
	}

	/** The contact owning `email`; starts loading the address book the first time. */
	byEmail(email: string | null | undefined): ContactDto | undefined {
		if (!email) return undefined;
		// Rows render often; after a failure (offline) only try again now and then.
		if (!this.loaded && !this.#loading && Date.now() - this.#failedAt > RETRY_MS) {
			void this.ensure().catch(() => undefined);
		}
		return this.#byEmail.get(email.toLowerCase());
	}

	/** `a` with its contact's name, when the address belongs to a contact. */
	named<T extends AddressDto | null>(a: T): T {
		const c = a ? this.byEmail(a.email) : undefined;
		return c && a ? { ...a, name: c.name } : a;
	}

	/** Queues a new contact; it shows at once, `pending` under a negative id. */
	async create(
		contact: NewContactDto,
		target?: Pick<AddressBookDto, 'accountId' | 'href'>
	): Promise<ContactDto> {
		const body: NewContactDto = { ...contact, opId: this.#opId() };
		if (target) {
			body.accountId = target.accountId;
			body.addressbookHref = target.href;
		}
		const written = await this.#resending(() => this.#api.createContact(body));
		this.#host.onOp?.(written.op);
		if (!written.contact) throw new Error('the server answered no contact');
		// The feed may have brought it, landed or dropped it before this answer.
		const landed = this.#renamed.get(written.contact.id);
		const now = this.get(landed ?? written.contact.id);
		if (now) return now;
		if (this.#goneNew.has(written.contact.id)) return written.contact;
		this.#put(written.contact);
		return written.contact;
	}

	/**
	 * Queues an edit and shows the server's answer: the contact as it shows
	 * with the edit, `pending`. A contact still being saved is edited once it
	 * has its server id.
	 */
	async update(id: number, change: ContactPatchDto): Promise<ContactDto> {
		const edit = ++this.#edits;
		const body: ContactPatchDto = { ...change, opId: this.#opId() };
		// Sent at once unless the contact still waits for its id.
		let target = this.#renamed.get(id) ?? (id > 0 ? id : await this.#saved(id));
		this.#editing.set(target, edit);
		try {
			let written: ContactWriteDto;
			try {
				written = await this.#resending(() => this.#api.updateContact(target, body));
			} catch (e) {
				if (!(e instanceof ApiError && e.status === CONFLICT && e.code === 'pending')) throw e;
				target = await this.#saved(target, true);
				this.#editing.set(target, edit);
				written = await this.#resending(() => this.#api.updateContact(target, body));
			}
			this.#host.onOp?.(written.op);
			const saved = written.contact ?? this.get(target);
			if (!saved) throw new Error('the server answered no contact');
			if (this.#editing.get(target) === edit) {
				this.#editing.delete(target);
				this.#settleEdit(target, saved, written.op.opId);
			}
			return saved;
		} finally {
			if (this.#editing.get(target) === edit) {
				this.#editing.delete(target);
				this.#flushDeferred(target);
			}
		}
	}

	/**
	 * Hides the contact now and deletes it after `delayMs`, unless the
	 * returned `undo` runs first. A page that unloads deletes at once.
	 */
	removeLater(id: number, delayMs: number, onfail: (e: unknown) => void): () => void {
		const contact = this.get(id);
		if (!contact) return () => {};
		this.#drop(id);
		const timer = setTimeout(() => void this.#commitDelete(id), delayMs);
		this.#held.set(id, { contact, timer, onfail });
		return () => {
			// A new contact may have landed under another id meanwhile.
			const at = this.#held.has(id) ? id : this.#renamed.get(id);
			const held = at === undefined ? undefined : this.#held.get(at);
			if (!held || at === undefined) return;
			clearTimeout(held.timer);
			this.#held.delete(at);
			this.#put(held.contact);
		};
	}

	async #commitDelete(id: number, keepalive = false): Promise<void> {
		const held = this.#held.get(id);
		if (!held) return;
		clearTimeout(held.timer);
		let target = id;
		try {
			// Still held while a new contact waits for its id, so it stays hidden when it lands.
			target = await this.#saved(id);
			if (this.#held.get(target) !== held) return;
			this.#held.delete(target);
			const opId = this.#opId();
			const written = await this.#resending(() => this.#api.deleteContact(target, opId, keepalive));
			this.#host.onOp?.(written.op);
			this.#drop(target);
		} catch (e) {
			const at = this.realId(id);
			if (this.#held.get(at) === held) this.#held.delete(at);
			// Gone already (another device): that is what was wanted.
			if (e instanceof ApiError && e.status === NOT_FOUND) return;
			this.#put(this.get(at) ?? held.contact);
			held.onfail(e);
		}
	}

	/**
	 * After the latest write of `id` is answered: the feed copy that came
	 * meanwhile wins when it is about this write or newer (the write already
	 * settled), else the answer does. Deleted meanwhile: nothing comes back.
	 */
	#settleEdit(id: number, saved: ContactDto, opId: string): void {
		const fed = this.#deferred.get(id);
		const had = this.#deferred.has(id);
		this.#deferred.delete(id);
		if (had && fed === null) return;
		if (!this.get(id)) return;
		const newer = fed && (fed.opId === opId || this.#settledOps.has(opId));
		this.#put(newer ? fed : saved);
	}

	/** A write failed: the feed copy that came meanwhile still applies. */
	#flushDeferred(id: number): void {
		if (!this.#deferred.has(id)) return;
		const fed = this.#deferred.get(id);
		this.#deferred.delete(id);
		if (fed) this.#put(fed);
		else this.#drop(id);
	}

	/** Shows a visibility or default change at once; the server's answer then replaces it. */
	async patchBook(change: AddressBookPatchDto): Promise<void> {
		const key = bookKey({ accountId: change.accountId, href: change.href });
		const before = this.books;
		this.books = this.books.map((b) => {
			if (change.default && b.accountId === change.accountId && bookKey(b) !== key) {
				return { ...b, isDefault: false };
			}
			if (bookKey(b) !== key) return b;
			return {
				...b,
				...(change.visible !== undefined ? { visible: change.visible } : {}),
				...(change.default ? { isDefault: true } : {}),
				...(change.sort !== undefined ? { sort: change.sort } : {})
			};
		});
		try {
			const saved = await this.#api.updateAddressBook(change);
			this.books = this.books.map((b) => (bookKey(b) === key ? saved : b));
		} catch (e) {
			this.books = before;
			throw e;
		}
	}

	/** Applies the `contact` and `address_book` entries of a change page, sorting once. */
	changes(page: ChangesDto): void {
		if (this.#buffered) {
			this.#buffered.push(page);
			return;
		}
		if (!this.loaded) return;
		for (const c of page.changes) {
			if (c.entity !== 'contact_op') continue;
			const op = c.payload as Partial<OpDto> | null;
			if (op?.opId && (c.op.kind === 'delete' || op.status === 'done')) {
				this.#settledOps.add(op.opId);
				if (this.#settledOps.size > 200)
					this.#settledOps.delete(this.#settledOps.values().next().value!);
			}
		}
		const books = page.changes.filter((c) => c.entity === 'address_book');
		if (books.length > 0) this.#bookChanges(books);
		const mine = page.changes.filter((c) => c.entity === 'contact');
		if (mine.length === 0) return;
		const byId = new Map(this.contacts.map((c) => [c.id, c]));
		let renamed = false;
		for (const c of mine) {
			const payload = c.payload as ContactDto | null;
			if (c.op.kind === 'delete' || !payload) {
				byId.delete(c.id);
				this.#unhold(c.id);
				if (this.#editing.has(c.id)) this.#deferred.set(c.id, null);
				if (c.id < 0) this.#goneNew.add(c.id);
				// A new contact that went away without landing (its create was discarded).
				if (c.id < 0 && !this.#renamed.has(c.id)) this.#settle(c.id, null);
				continue;
			}
			if (payload.id > 0) {
				const held = [...this.#held.values()].map((h) => h.contact);
				const pending = [...byId.values(), ...held].find(
					(p) => p.id < 0 && sameContact(p, payload)
				);
				if (pending) {
					byId.delete(pending.id);
					renamed = this.#rename(pending.id, payload.id) || renamed;
				}
			}
			if (this.#held.has(payload.id)) {
				this.#held.get(payload.id)!.contact = payload;
			} else if (this.#editing.has(payload.id)) {
				this.#deferred.set(payload.id, payload);
			} else {
				byId.set(payload.id, payload);
			}
		}
		this.contacts = [...byId.values()].sort(compareContacts);
		if (renamed) this.#renames++;
	}

	#bookChanges(changes: ChangesDto['changes']): void {
		let list = this.books;
		for (const c of changes) {
			const payload = c.payload as AddressBookDto | null;
			list = list.filter((b) => b.id !== c.id && (!payload || bookKey(b) !== bookKey(payload)));
			if (c.op.kind !== 'delete' && payload) list.push(payload);
		}
		this.books = list.sort(
			(a, b) =>
				a.accountId - b.accountId ||
				(a.sort ?? Infinity) - (b.sort ?? Infinity) ||
				a.href.localeCompare(b.href)
		);
		if (this.books.length > 0) this.configured = true;
	}

	/** Records that `from` landed as `to`; moves a held delete along. */
	#rename(from: number, to: number): boolean {
		if (this.#renamed.get(from) === to) return false;
		this.#renamed.set(from, to);
		const held = this.#held.get(from);
		if (held) {
			this.#held.delete(from);
			this.#held.set(to, held);
		}
		this.#settle(from, to);
		return true;
	}

	#settle(id: number, to: number | null): void {
		const waiters = this.#waiting.get(id);
		this.#waiting.delete(id);
		for (const done of waiters ?? []) done(to);
	}

	/** `id` once the contact is on the server: a new contact's waits for its real id. */
	async #saved(id: number, wait = false): Promise<number> {
		const known = this.#renamed.get(id);
		if (known !== undefined) return known;
		if (id > 0 && !wait) return id;
		if (id > 0) throw new NotSavedYet();
		const to = await new Promise<number | null>((resolve, reject) => {
			const waiters = this.#waiting.get(id) ?? new Set();
			const timer = setTimeout(() => {
				waiters.delete(done);
				reject(new NotSavedYet());
			}, this.#host.savedWaitMs ?? SAVED_WAIT_MS);
			const done = (to: number | null) => {
				clearTimeout(timer);
				resolve(to);
			};
			waiters.add(done);
			this.#waiting.set(id, waiters);
		});
		if (to === null)
			throw new ApiError(NOT_FOUND, { error: 'not_found', message: 'no such contact' });
		return to;
	}

	async #resending<T>(send: () => Promise<T>): Promise<T> {
		for (let resends = 0; ; resends++) {
			try {
				return await send();
			} catch (e) {
				if (!(e instanceof TypeError) || resends >= MAX_RESENDS) throw e;
				await new Promise((r) => setTimeout(r, this.#host.resendDelayMs ?? 800));
			}
		}
	}

	#unhold(id: number): void {
		const held = this.#held.get(id);
		if (!held) return;
		clearTimeout(held.timer);
		this.#held.delete(id);
	}

	#opId(): string {
		return this.#host.uuid?.() ?? crypto.randomUUID();
	}

	#put(contact: ContactDto): void {
		const rest = this.contacts.filter((c) => c.id !== contact.id);
		rest.push(contact);
		this.contacts = rest.sort(compareContacts);
	}

	#drop(id: number): void {
		this.contacts = this.contacts.filter((c) => c.id !== id);
	}
}
