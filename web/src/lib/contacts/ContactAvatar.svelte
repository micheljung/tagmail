<script lang="ts">
	import { labelHue } from '../format';
	import { initials } from './contacts';

	let {
		name,
		seed,
		size = 40
	}: {
		name: string;
		/** What picks the colour: the primary email, so the sender avatar in mail matches. */
		seed: string;
		size?: number;
	} = $props();
</script>

<span class="avatar" style:--hue={labelHue(seed)} style:--size="{size}px" aria-hidden="true">
	{initials(name)}
</span>

<style>
	.avatar {
		display: grid;
		flex: none;
		place-items: center;
		width: var(--size);
		height: var(--size);
		border-radius: 50%;
		background: oklch(0.62 0.13 var(--hue));
		color: #fff;
		font-size: calc(var(--size) * 0.4);
		font-weight: 620;
		letter-spacing: 0.01em;
		line-height: 1;
		user-select: none;
	}
</style>
