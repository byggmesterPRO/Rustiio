<script>
  // Provera odluke za jedan naslov: šta bi TV dobio i zašto.
  //
  // Odluka zavisi od zaglavlja uređaja, pa server prima `?device=<ključ>` i tada
  // računa po zapamćenom uređaju (UA/IP iz baze), a ne po pregledniku koji pita.
  // Bez toga bi panel pokazivao odluku za `generic` profil, što nije istina.
  import { t } from '../lib/i18n.svelte.js'
  import { store } from '../lib/store.svelte.js'
  import { get } from '../lib/api.js'
  import Icon from './Icon.svelte'

  let device = $state('')
  let query = $state('')
  let results = $state([])
  let picked = $state(null)
  let decision = $state(null)
  let busy = $state(false)
  let error = $state('')
  let profiles = $state([])

  $effect(() => {
    get('/api/profiles')
      .then((data) => (profiles = data.profiles ?? []))
      .catch(() => (profiles = []))
  })

  /// Cilj transcodea stoji u profilu uređaja, ne u globalnom configu — zato se
  /// ovdje čita iz profila koji je stvarno presudio.
  const target = $derived(
    profiles.find((item) => item.id === decision?.profile)?.target ?? null,
  )

  const devices = $derived(
    (store.devices?.devices ?? []).filter((item) => item.key).slice(0, 12),
  )

  /// Dubina boje iz `pix_fmt` (10-bit = yuv420p10le) — polja `bit_depth` nema.
  function bitDepth(pix) {
    const match = String(pix ?? '').match(/p10|10le|10be/)
    return match ? '10-bit' : pix ? '8-bit' : '—'
  }

  let searchSeq = 0
  let searchTimer
  let checkSeq = 0

  // Debounce: pretraga na svako slovo je slala zahtev po kucanju, a stariji
  // odgovor je umeo da pregazi noviji.
  function onQuery() {
    clearTimeout(searchTimer)
    searchTimer = setTimeout(() => search(), 250)
  }

  async function search() {
    const q = query.trim()
    if (q.length < 2) {
      results = []
      return
    }
    const seq = ++searchSeq
    try {
      // `/api/search` je FTS pretraga cijele knjižnice; `/api/browse?q=` traži
      // samo unutar jedne mape (na vrhu stabla uvijek vrati ništa).
      const data = await get(`/api/search?q=${encodeURIComponent(q)}&limit=12`)
      if (seq !== searchSeq) return
      error = ''
      results = (data.hits ?? [])
        .filter((hit) => hit.kind === 'video')
        .map((hit) => ({
          id: String(hit.id),
          title: hit.title || hit.file || String(hit.path ?? '').split('/').pop(),
        }))
  } catch (greska) {
      if (seq === searchSeq) error = greska?.message ?? String(greska)
    }
  }

  async function check(item) {
    const seq = ++checkSeq
    picked = item
    results = []
    busy = true
    error = ''
    try {
      const suffix = device ? `?device=${encodeURIComponent(device)}` : ''
      const odgovor = await get(`/api/decision/${encodeURIComponent(item.id)}${suffix}`)
      if (seq !== checkSeq) return
      decision = odgovor
    } catch (greska) {
      if (seq !== checkSeq) return
      decision = null
      error = greska?.message ?? String(greska)
    } finally {
      if (seq === checkSeq) busy = false
    }
  }

  const media = $derived(decision?.media ?? {})
  const video = $derived(media.video ?? {})
  const audio = $derived(media.audio ?? {})
  const transcode = $derived(String(decision?.mode ?? '').startsWith('transcode'))

  /// Server šalje razloge kao jedan string odvojen tačka-zarezom, ne kao popis.
  const reasons = $derived(
    String(decision?.reasons ?? '')
      .split(';')
      .map((reason) => reason.trim())
      .filter(Boolean),
  )
</script>

<div class="panel">
  <div class="panel-head">
    <h2>{t('decision.title')}</h2>
    <p>{t('decision.help')}</p>
  </div>
  <div class="panel-body">
    <div class="dc-bar">
      <select class="select" bind:value={device} aria-label={t('decision.device')}>
        <option value="">{t('decision.browser')}</option>
        {#each devices as item (item.key)}
          <option value={item.key}>{item.friendly_name || item.ip || item.key}</option>
        {/each}
      </select>
      <input
        class="input"
        style="flex: 1 1 240px"
        placeholder={t('decision.title_placeholder')}
        aria-label={t('decision.title_placeholder')}
        bind:value={query}
        oninput={onQuery}
      />
    </div>

    {#if results.length}
      <div class="dc-results">
        {#each results as item (item.id)}
          <button class="dc-hit" type="button" onclick={() => check(item)}>
            <span class="grow">{item.title}</span>
            <span class="tiny faint mono">{item.kind}</span>
          </button>
        {/each}
      </div>
    {/if}

    {#if error}
      <div class="dc-err">{error}</div>
    {/if}

    {#if busy}
      <div class="empty">{t('decision.checking')}</div>
    {:else if decision}
      <div class="dc-head">
        <span class="badge" class:ok={!transcode} class:info={transcode}>
          {transcode ? t('decision.transcode') : t('decision.direct')}
        </span>
        <span class="grow"><b>{decision.title}</b></span>
        <span class="tag mono" title={decision.evaluated_for ?? ''}>{decision.profile}</span>
      </div>

      {#if decision.evaluated_for}
        <div class="tiny faint dc-for">{t('decision.evaluated_for')} <span class="mono">{decision.evaluated_for}</span></div>
      {/if}

      <div class="dc-grid">
        <div>
          <div class="tiny faint">{t('decision.video')}</div>
          <div class="small">
            {video.codec ?? '—'} · {video.width ?? '?'}×{video.height ?? '?'} · {bitDepth(video.pix_fmt)}
            {#if video.profile}<span class="faint"> · {video.profile}</span>{/if}
          </div>
        </div>
        <div>
          <div class="tiny faint">{t('decision.audio')}</div>
          <div class="small">{audio.codec ?? '—'} · {audio.channels ?? '?'} ch</div>
        </div>
        {#if decision.resource}
          <div>
            <div class="tiny faint">{t('decision.sent')}</div>
            <div class="small mono">{decision.resource}</div>
          </div>
        {/if}
        {#if target && transcode}
          <div>
            <div class="tiny faint">{t('decision.target')}</div>
            <div class="small">
              {target.container ?? '—'} · {target.video_codec ?? '—'} · {target.audio_codec ?? '—'}
              {target.audio_channels ?? 2} ch
              {#if target.max_bitrate_kbps}<span class="faint"> · {target.max_bitrate_kbps} kb/s</span>{/if}
            </div>
          </div>
        {/if}
      </div>

      {#if reasons.length}
        <ul class="dc-reasons">
          {#each reasons as reason}
            <li>{reason}</li>
          {/each}
        </ul>
      {/if}
    {:else}
      <div class="empty">{t('decision.placeholder')}</div>
    {/if}
  </div>
</div>

<style>
  .dc-bar { display: flex; flex-wrap: wrap; gap: 8px; margin-bottom: 10px; }
  .dc-results { display: flex; flex-direction: column; border: 1px solid var(--line); border-radius: var(--radius-sm); margin-bottom: 12px; }
  .dc-hit {
    display: flex; align-items: center; gap: 10px; width: 100%;
    padding: 8px 11px; text-align: left; cursor: pointer;
    background: none; border: 0; border-bottom: 1px solid var(--line);
    color: inherit; font: inherit;
  }
  .dc-hit:last-child { border-bottom: 0; }
  .dc-hit:hover { background: var(--surface-3); }
  .dc-err { color: var(--err); font-size: 13px; margin-bottom: 10px; }
  .dc-head { display: flex; align-items: center; gap: 10px; flex-wrap: wrap; margin-bottom: 8px; }
  .dc-for { margin-bottom: 10px; overflow-wrap: anywhere; }
  .dc-grid { display: grid; grid-template-columns: repeat(auto-fit, minmax(180px, 1fr)); gap: 10px 18px; margin-bottom: 10px; }
  .dc-reasons { margin: 0; padding-left: 18px; color: var(--dim); font-size: 12.5px; line-height: 1.5; }
  .dc-reasons li { margin-bottom: 2px; }
</style>
