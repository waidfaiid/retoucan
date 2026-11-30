<script lang="ts">
	import { retouchBlocked, type Config, type LightroomState, type StyleSummary } from '$lib/api';

	let {
		config,
		styles,
		lr,
		save
	}: { config: Config; styles: StyleSummary[]; lr: LightroomState; save: (c: Config) => Promise<void> } = $props();

	const OPTIONS = [
		{ id: 'subject', label: 'Brighten subject', text: 'Lifts the people in the frame a little so they stand out.' },
		{ id: 'background', label: 'Darken background', text: 'Pulls the background down slightly to match.' },
		{ id: 'skin', label: 'Smooth skin', text: 'Softens skin texture on faces without blurring eyes or hair.' },
		{ id: 'teeth', label: 'Whiten teeth', text: 'Brightens teeth and takes out yellow.' },
		{ id: 'eyes', label: 'Brighten eyes', text: 'Adds clarity and light to the whites and irises.' },
		{ id: 'sky', label: 'Deepen sky', text: 'Brings back highlight detail and color in skies.' }
	];

	let lightcraft = $derived(config.host === 'lightcraft');
	let style = $derived(styles.find((s) => s.id === config.style) ?? styles[0]);

	function toggle(id: string) {
		const on = config.retouch.includes(id);
		save({ ...config, retouch: on ? config.retouch.filter((r) => r !== id) : [...config.retouch, id] });
	}
</script>

<div class="page">
	<header>
		<h2>Retouch</h2>
		<p class="muted">
			{#if lightcraft}
				LightCraft selects subjects, skies and backgrounds itself, and finds skin, teeth and eyes with its optional SAM 3
				model. Retoucan adds the masks; you can tweak or delete any of them in LightCraft's Masking panel.
			{:else}
				Lightroom finds faces, teeth, eyes, skies and subjects with its own AI masks. Retoucan adds the masks; you can tweak
				or delete any of them in Lightroom's Masking panel.
			{/if}
		</p>
	</header>
	<div class="grid">
		{#each OPTIONS as o}
			{@const on = config.retouch.includes(o.id)}
			{@const learned = style?.retouch_learned.includes(o.id)}
			{@const blocked = retouchBlocked(lr, o.id)}
			<button class="card opt" class:on class:blocked onclick={() => toggle(o.id)}>
				<div class="top">
					<h3>{o.label}</h3>
					<span class="switch" class:on></span>
				</div>
				<p class="muted">{o.text}</p>
				{#if blocked}
					<span class="pill needs">Needs LightCraft's SAM 3 model (Masking ▸ Object offers the download). Skipped until then.</span>
				{:else if learned}
					<span class="pill learned">Uses the amounts from “{style.name}”</span>
				{/if}
			</button>
		{/each}
	</div>
	<p class="muted small">
		{lightcraft ? 'Changes apply to the next photos you edit.' : 'Changes to retouch amounts reach Lightroom the next time it starts.'}
	</p>
</div>

<style>
	.page {
		padding: 28px 32px;
		display: flex;
		flex-direction: column;
		gap: 20px;
	}
	header h2 {
		font-size: 26px;
		margin-bottom: 4px;
	}
	header p {
		max-width: 680px;
	}
	.grid {
		display: grid;
		grid-template-columns: repeat(auto-fill, minmax(260px, 1fr));
		gap: 14px;
	}
	.opt {
		text-align: left;
		display: flex;
		flex-direction: column;
		gap: 8px;
		transition: border-color 0.15s;
	}
	.opt.on {
		border-color: var(--beak);
	}
	.top {
		display: flex;
		justify-content: space-between;
		align-items: center;
	}
	.switch {
		width: 38px;
		height: 22px;
		border-radius: 99px;
		background: var(--line);
		position: relative;
		transition: background 0.15s;
		flex: none;
	}
	.switch::after {
		content: '';
		position: absolute;
		top: 3px;
		left: 3px;
		width: 16px;
		height: 16px;
		border-radius: 50%;
		background: #fff;
		transition: transform 0.15s;
	}
	.switch.on {
		background: var(--beak);
	}
	.switch.on::after {
		transform: translateX(16px);
	}
	.blocked {
		opacity: 0.6;
	}
	.needs {
		align-self: flex-start;
		color: var(--muted, #a1a1a1);
		white-space: normal;
		text-align: left;
	}
	.learned {
		align-self: flex-start;
		color: var(--beak-2);
	}
	.small {
		font-size: 13px;
	}
</style>
