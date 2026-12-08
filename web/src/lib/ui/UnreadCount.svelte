<script lang="ts">
	let { count }: { count: number } = $props();
</script>

{#if count > 0}
	<span class="unread" aria-label="{count} unread">{count.toLocaleString()}</span>
{/if}

<style>
	.unread {
		flex: none;
		margin-left: auto;
		color: var(--ink);
		font-size: 12px;
		font-weight: 700;
		font-variant-numeric: tabular-nums;
	}

	:global([aria-current='page']) > .unread {
		color: inherit;
	}
</style>
