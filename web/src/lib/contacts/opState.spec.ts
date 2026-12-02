import type { ContactOpInfoDto } from '@tagmail/api-types';
import { describe, expect, it } from 'vitest';
import { contactNote, describeContactOp } from './opState';

const info = (patch: Partial<ContactOpInfoDto> = {}): ContactOpInfoDto => ({
	addressbookHref: '/dav/personal/',
	uid: 'ana',
	name: 'Ana Sousa',
	conflict: false,
	...patch
});

describe('describeContactOp', () => {
	it('names the change and the contact', () => {
		expect(describeContactOp('contact.create', info())).toBe('Add Ana Sousa to contacts');
		expect(describeContactOp('contact.update', info())).toBe('Save changes to Ana Sousa');
		expect(describeContactOp('contact.delete', info({ name: null }))).toBe(
			'Delete a contact from contacts'
		);
	});
});

describe('contactNote', () => {
	it('says nothing while the op is open', () => {
		expect(contactNote('pending', 'contact.update', info())).toBeNull();
	});

	it('offers to keep mine or use the server version on a conflict', () => {
		expect(contactNote('failed', 'contact.update', info({ conflict: true }))).toEqual({
			text: "Changed elsewhere too — your edit wasn't saved",
			retryLabel: 'Keep mine',
			discardLabel: 'Use server version'
		});
	});

	it('names what a plain failure leaves undone', () => {
		expect(contactNote('failed', 'contact.create', info())).toMatchObject({
			text: 'Not saved to your address book yet',
			discardLabel: 'Discard'
		});
		expect(contactNote('failed', 'contact.delete', info())).toMatchObject({
			discardLabel: 'Keep contact'
		});
	});
});
