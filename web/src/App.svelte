<script>
  // Okvir: lijevi stupac (navigacija), zaglavlje s naslovom stranice i stanjem,
  // sadržaj stranice i poruke. Na mobitelu navigacija ide u zaglavlje.
  import { onMount, onDestroy } from 'svelte'
  import Icon from './components/Icon.svelte'
  import { t, i18n } from './lib/i18n.svelte.js'
  import { store, start, stop, dismissToast, refreshStatus, rescan, restartServer, refreshAllImages, toast } from './lib/store.svelte.js'
  import { get, put } from './lib/api.js'
  import { TABS, TAB_IDS } from './lib/nav.js'
  import Sidebar from './components/Sidebar.svelte'
  import Dashboard from './routes/Dashboard.svelte'
  import Library from './routes/Library.svelte'
  import Devices from './routes/Devices.svelte'
  import Logs from './routes/Logs.svelte'
  import Settings from './routes/Settings.svelte'

  // Ruta iz adrese: `#/settings`. Sve ostalo (npr. `#server` iz skoka na sekciju
  // unutar Postavki) **nije** ruta i ne smije mijenjati stranicu — inače klik na
  // sekciju Postavki baci korisnika na Overview.
  const hashRoute = () => {
    // Prazna adresa i `#/` su Pregled (naslovnica).
    if (!location.hash || location.hash === '#' || location.hash === '#/') return 'dashboard'
    const match = location.hash.match(/^#\/([a-z-]+)$/)
    return match && TAB_IDS.includes(match[1]) ? match[1] : null
  }

  let tab = $state(hashRoute() ?? 'dashboard')

  const current = $derived(TABS.find((item) => item.id === tab) ?? TABS[0])
  const online = $derived(store.logSocket === 'open')
  const counts = $derived(store.status?.counts ?? {})

  function go(next) {
    tab = next
    if (location.hash !== `#/${next}`) location.hash = `#/${next}`
    window.scrollTo({ top: 0, behavior: 'smooth' })
  }

  /// Jezik se pamti na serveru (`config.ui.language`) da ga dobiju i drugi uređaji.
  async function persistLanguage(choice) {
    try {
      const currentConfig = await get('/api/settings')
      const config = { ...currentConfig.config, ui: { ...(currentConfig.config.ui ?? {}), language: choice } }
      await put('/api/settings', config)
    } catch (error) {
      // Nije kritično: jezik i dalje vrijedi u ovom browseru.
      console.warn('jezik nije spremljen na server:', error)
    }
  }

  onMount(() => {
    start()
    // Mijenjaj stranicu samo kad je u adresi **ruta** (`#/postavke`); skok na
    // sekciju unutar Postavki (`#server`) ne smije vratiti korisnika na Pregled.
    const onHash = () => {
      const route = hashRoute()
      if (route) tab = route
    }
    window.addEventListener('hashchange', onHash)
    return () => window.removeEventListener('hashchange', onHash)
  })

  onDestroy(() => stop())

  // Kontrole koje su na telefonu (sidebar je sakriven pod 1000 px) inace nedostupne.
  let osvjezavamSlike = $state(false)
  async function osvjeziSlikeTelefon() {
    osvjezavamSlike = true
    try {
      const broj = await refreshAllImages()
      toast('ok', `${t('common.refresh_images_done')}: ${broj}`)
    } catch (greska) {
      toast('err', `${t('common.error')}: ${greska?.message ?? greska}`)
    } finally {
      osvjezavamSlike = false
    }
  }
</script>

<div class="shell">
  <Sidebar {tab} ontab={go} onlanguage={persistLanguage} />

  <div class="main">
    <header class="topbar">
      <div class="topbar-title">
        <div class="page-title">{t(`nav.${current.id}`)}</div>
        <!-- Podnaslov nosi stvarni podatak, ne prepričan naslov stranice. -->
        <div class="page-sub hide-sm">
          {#if tab === 'dashboard'}
            <span class="mono">{store.status?.base_url ?? ''}</span>
          {:else if tab === 'library'}
            {store.status?.items ?? 0} {t('dash.items')} · {counts.videos ?? 0} {t('dash.video')}
          {:else if tab === 'devices'}
            {store.devices?.devices?.length ?? 0} {t('dash.devices')} · {store.profiles?.profiles?.length ?? 0} {t('devices.profiles_title')}
          {:else if tab === 'logs'}
            {store.logs.length} {t('logs.lines')}
          {/if}
        </div>
      </div>

      <span class="spacer"></span>

      <span class="badge {online ? 'ok' : 'err'}" title={t('side.live_log')}>
        <span class="dot" class:off={!online}></span>
        {online ? (t('app.connected')) : (t('app.no_log_stream'))}
      </span>

      <nav class="mobile-tabs">
        {#each TABS as item}
          <button class="nav-item" class:active={tab === item.id} onclick={() => go(item.id)}>
            <span class="ico"><Icon name={item.id} /></span>
            {t(`nav.${item.id}`)}
          </button>
        {/each}
      </nav>
      <div class="mobile-actions">
        <button class="btn sm" onclick={osvjeziSlikeTelefon} disabled={osvjezavamSlike}>
          <Icon name="image" size={14} /> {osvjezavamSlike ? t('common.refresh_images_working') : t('common.refresh_images')}
        </button>
        <button class="btn sm" onclick={() => rescan()}>
          <Icon name="refresh" size={14} /> {t('common.scan')}
        </button>
        <button class="btn sm ghost" onclick={() => restartServer()}>
          <Icon name="power" size={14} /> {t('common.restart')}
        </button>
      </div>
    </header>

    <main class="page">
      {#if tab === 'dashboard'}<Dashboard onopen={go} />
      {:else if tab === 'library'}<Library />
      {:else if tab === 'devices'}<Devices />
      {:else if tab === 'logs'}<Logs />
      {:else if tab === 'settings'}<Settings />{/if}
    </main>
  </div>
</div>

<div class="toasts" aria-live="polite">
  {#each store.toasts as toast (toast.id)}
    <div class="toast {toast.kind}" role="status">
      <span>{toast.text}</span>
      <button class="x" aria-label={t('common.close')} title={t('common.close')} onclick={() => dismissToast(toast.id)}>
        <Icon name="close" size={14} />
      </button>
    </div>
  {/each}
</div>

<style>
  .topbar-title { min-width: 0; }
</style>
