import type { ContactOpInfoDto, OpKindDto } from '@tagmail/api-types';

/** "Add Ana Sousa to contacts", for the unsynced panel. */
export function describeContactOp(kind: OpKindDto, contact: ContactOpInfoDto): string {
	const who = contact.name?.trim() || 'a contact';
	switch (kind) {
		case 'contact.create':
			return `Add ${who} to contacts`;
		case 'contact.delete':
			return `Delete ${who} from contacts`;
		default:
			return `Save changes to ${who}`;
	}
}

export interface ContactNote {
	text: string;
	retryLabel: string;
	discardLabel: string;
}

/** What a failed contact op means to the person, with its two ways out. */
export function contactNote(
	status: string,
	kind: OpKindDto,
	contact: ContactOpInfoDto
): ContactNote | null {
	if (status !== 'failed') return null;
	if (contact.conflict) {
		return {
			text: "Changed elsewhere too — your edit wasn't saved",
			retryLabel: 'Keep mine',
			discardLabel: 'Use server version'
		};
	}
	return {
		text:
			kind === 'contact.create'
				? 'Not saved to your address book yet'
				: kind === 'contact.delete'
					? 'Not deleted from your address book'
					: "Your edit wasn't saved to your address book",
		retryLabel: 'Retry',
		discardLabel:
			kind === 'contact.create'
				? 'Discard'
				: kind === 'contact.delete'
					? 'Keep contact'
					: 'Undo my change'
	};
}
