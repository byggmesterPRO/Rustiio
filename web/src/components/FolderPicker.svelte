<script>
  // Biranje mape s videom: pregleda datotečni sustav servera, korisnik samo klikne.
  // Isto radi u browseru i u desktop aplikaciji jer je sučelje jedno te isto.
  import { t } from '../lib/i18n.svelte.js'
  import { trapFocus } from '../lib/focus.js'

  let { open = false, start = '', onpick = () => {}, onclose = () => {} } = $props()


  let path = $state('')
  let listing = $state(null)
  let error = $state('')
  let busy = $state(false)

  // Mrvice moraju dati **apsolutnu** putanju — inače se u config spremi
  // "Users/vaha/…" i server ga odbije ("mapa mora biti apsolutna putanja").
  let segments = $derived.by(() => {
    const raw = String(path ?? '')
    const parts = raw.split(/[/\\]/).filter(Boolean)
    const windows = /^[A-Za-z]:/.test(raw)
    const root = windows ? `${parts[0]}\\` : '/'
    const rest = windows ? parts.slice(1) : parts
    return rest.map((name, index) => ({ name, path: root + rest.slice(0, index + 1).join('/') }))
  })

  const isAbsolute = (candidate) => String(candidate ?? '').startsWith('/') || /^[A-Za-z]:[/\\]/.test(String(candidate ?? ''))

  let loadSeq = 0
  async function load(target) {
    const seq = ++loadSeq
    busy = true
    error = ''
    try {
      const query = target ? `?path=${encodeURIComponent(target)}` : ''
      const response = await fetch(`/api/fs/list${query}`, { headers: { accept: 'application/json' } })
      // Brzi klik A pa B: sporiji odgovor za A ne sme pregaziti prikaz B.
      if (seq !== loadSeq) return
      const text = await response.text()
      if (seq !== loadSeq) return
      let data = null
      try {
        data = JSON.parse(text)
      } catch {
        data = null
      }
      if (!response.ok) throw new Error(data?.greska || text.trim() || `HTTP ${response.status}`)
      if (!data) throw new Error(`HTTP ${response.status}`)
      listing = data
      path = listing.path ?? ''
      error = listing.error ?? ''
    } catch (failure) {
      if (seq === loadSeq) error = String(failure?.message ?? failure)
    } finally {
      if (seq === loadSeq) busy = false
    }
  }

  $effect(() => {
    if (open) load(start || '')
  })

  function onKey(event) {
    if (event.key === 'Escape' && open) onclose()
  }

  /// Odabir je moguć samo s apsolutnom putanjom — server takvu i traži.
  function useFolder() {
    if (!isAbsolute(path)) {
      error = t('picker.notAbsolute')
      return
    }
    onpick(path)
    onclose()
  }
</script>

<svelte:window onkeydown={onKey} />

{#if open}
  <div class="picker-backdrop" role="presentation" onclick={(event) => event.target === event.currentTarget && onclose()}>
    <div class="picker" role="dialog" aria-modal="true" aria-label={t('picker.title')} use:trapFocus>
      <header class="picker-head">
        <b>{t('picker.title')}</b>
        <button class="btn ghost" type="button" title={t('picker.cancel')} onclick={onclose}>✕</button>
      </header>

      <div class="picker-path mono" title={path}>{path}</div>

      <div class="picker-crumbs">
        {#each segments as segment, index}
          <button class="picker-crumb" type="button" onclick={() => load(segment.path)}>{segment.name}</button>
          {#if index < segments.length - 1}<span class="picker-sep">›</span>{/if}
        {/each}
        {#if listing?.parent}
          <button class="btn ghost sm" type="button" title={t('picker.up')} onclick={() => load(listing.parent)}>↑</button>
        {/if}
        <span class="picker-count">
          {t('picker.here')}: {listing?.videos ?? 0}
        </span>
      </div>

      {#if listing?.shortcuts?.length}
        <div class="picker-short">
          <span class="picker-label">{t('picker.shortcuts')}</span>
          {#each listing.shortcuts as shortcut}
            <button class="picker-chip" type="button" onclick={() => load(shortcut.path)}>{shortcut.name}</button>
          {/each}
        </div>
      {/if}

      {#if error}
        <p class="picker-error">⚠ {error}</p>
      {/if}

      <div class="picker-list">
        {#if busy && !listing?.dirs?.length}
          <p class="hint">{t('picker.loading')}</p>
        {:else if !listing?.dirs?.length}
          <p class="hint">{t('picker.empty')}</p>
        {:else}
          {#each listing.dirs as dir}
            <button class="picker-row" type="button" onclick={() => load(dir.path)}>
              <svg class="picker-icon" viewBox="0 0 16 16" width="15" height="15" aria-hidden="true">
                <path d="M1.5 3.5h4.2l1.3 1.6h7.5v7.4a1 1 0 0 1-1 1h-11a1 1 0 0 1-1-1V3.5z" fill="none" stroke="currentColor" stroke-width="1.2" stroke-linejoin="round" />
              </svg>
              <span class="picker-name">{dir.name}</span>
              <span class="picker-meta">
                {#if dir.videos}<span class="badge ok">{t('picker.videos')}: {dir.videos}</span>{/if}
                {#if dir.folders}<span class="badge">{t('picker.inside')}: {dir.folders}</span>{/if}
              </span>
            </button>
          {/each}
        {/if}
      </div>

      <footer class="picker-foot">
        <span class="picker-picked mono">{t('picker.chosen')}: {path}</span>
        <span class="spacer"></span>
        <button class="btn" type="button" onclick={onclose}>{t('picker.cancel')}</button>
        <button class="btn primary" type="button" disabled={busy} onclick={useFolder}>
          {t('picker.pick')}
        </button>
      </footer>
    </div>
  </div>
{/if}
