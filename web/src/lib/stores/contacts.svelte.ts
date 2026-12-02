import type {
	AddressDto,
	ChangesDto,
	ContactDto,
	ContactPatchDto,
	NewContactDto
} from '@tagmail/api-types';
import { compareContacts, patched, undoOf } from '../contacts/contacts';
import { ApiError, type Api } from '../transport';

const RETRY_MS = 30_000;
const NOT_FOUND = 404;

/** A delete held back while its toast offers Undo. */
interface HeldDelete {
	contact: ContactDto;
	timer: ReturnType<typeof setTimeout>;
	onfail: (e: unknown) => void;
}

/**
 * The address book, loaded on first use. Names in mail and calendar come
 * from here, so it also answers "who is this address?" without a request.
 */
export class ContactsStore {
	contacts = $state.raw<ContactDto[]>([]);
	loaded = $state(false);
	error = $state<unknown>(null);

	readonly #api: Api;
	/** Bumped by every load and by `clear()`; an older load's answer is dropped. */
	#generation = 0;
	#loading: Promise<void> | null = null;
	/** Change pages that arrived while a load ran; applied on top of its answer. */
	#buffered: ChangesDto[] | null = null;
	#failedAt = -Infinity;
	/** The latest edit per contact; older answers and feed echoes must not undo it. */
	readonly #editing = new Map<number, number>();
	#edits = 0;
	readonly #held = new Map<number, HeldDelete>();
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

	constructor(api: Api) {
		this.#api = api;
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

	/** Fetches the list again (joining a running fetch). */
	load(): Promise<void> {
		if (this.#loading) return this.#loading;
		const generation = ++this.#generation;
		this.#buffered = [];
		const run = this.#api.contacts().then(
			(list) => {
				if (generation !== this.#generation) return;
				this.contacts = list.filter((c) => !this.#held.has(c.id)).sort(compareContacts);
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

	/** After logout: forgets the list and drops answers still on their way. */
	clear(): void {
		this.#generation++;
		this.#loading = null;
		this.#buffered = null;
		for (const held of this.#held.values()) clearTimeout(held.timer);
		this.#held.clear();
		this.#editing.clear();
		this.contacts = [];
		this.loaded = false;
		this.error = null;
	}

	get(id: number): ContactDto | undefined {
		return this.contacts.find((c) => c.id === id);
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

	async create(contact: NewContactDto): Promise<ContactDto> {
		const created = await this.#api.createContact(contact);
		this.#put(created);
		return created;
	}

	/**
	 * Shows the change at once. Only the latest edit of a contact settles it:
	 * its answer replaces the contact, its failure puts back the fields it
	 * changed (not a snapshot that may be stale by then).
	 */
	async update(id: number, change: ContactPatchDto): Promise<ContactDto> {
		const edit = ++this.#edits;
		this.#editing.set(id, edit);
		const current = this.get(id);
		const undo = current ? undoOf(current, change) : null;
		if (current) this.#put(patched(current, change));
		try {
			const saved = await this.#api.updateContact(id, change);
			if (this.#editing.get(id) === edit) {
				this.#editing.delete(id);
				// Deleted meanwhile: a late answer must not bring it back.
				if (this.get(id)) this.#put(saved);
			}
			return saved;
		} catch (e) {
			if (this.#editing.get(id) === edit) {
				this.#editing.delete(id);
				const now = this.get(id);
				if (now && undo) this.#put(patched(now, undo));
			}
			throw e;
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
			const held = this.#held.get(id);
			if (!held) return;
			clearTimeout(held.timer);
			this.#held.delete(id);
			this.#put(held.contact);
		};
	}

	async #commitDelete(id: number, keepalive = false): Promise<void> {
		const held = this.#held.get(id);
		if (!held) return;
		clearTimeout(held.timer);
		this.#held.delete(id);
		try {
			await this.#api.deleteContact(id, keepalive);
		} catch (e) {
			// Gone already (another device): that is what was wanted.
			if (e instanceof ApiError && e.status === NOT_FOUND) return;
			this.#put(held.contact);
			held.onfail(e);
		}
	}

	/** Applies the `contact` entries of a change page, sorting once. */
	changes(page: ChangesDto): void {
		if (this.#buffered) {
			this.#buffered.push(page);
			return;
		}
		if (!this.loaded) return;
		const mine = page.changes.filter((c) => c.entity === 'contact');
		if (mine.length === 0) return;
		const byId = new Map(this.contacts.map((c) => [c.id, c]));
		for (const c of mine) {
			const payload = c.payload as ContactDto | null;
			if (c.op.kind === 'delete' || !payload) {
				byId.delete(c.id);
				const held = this.#held.get(c.id);
				if (held) {
					clearTimeout(held.timer);
					this.#held.delete(c.id);
				}
			} else if (!this.#editing.has(c.id) && !this.#held.has(c.id)) {
				byId.set(c.id, payload);
			}
		}
		this.contacts = [...byId.values()].sort(compareContacts);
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
