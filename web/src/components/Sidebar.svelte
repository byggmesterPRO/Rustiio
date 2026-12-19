<script>
  // Lijevi stupac: znak, navigacija i stanje servera u podnožju.
  import { t, i18n, setLocale, languages } from '../lib/i18n.svelte.js'
  import { store, rescan, restartServer, refreshAllImages, toast } from '../lib/store.svelte.js'
  import { uptime } from '../lib/format.js'
  import { TABS } from '../lib/nav.js'
  import Icon from './Icon.svelte'

  let { tab, ontab, onlanguage } = $props()

  let osvjezavam = $state(false)
  let osvjezeno = $state(0)

  /* Osvjezi postere/metapodatke za cijelu knjiznicu: korijenske mape
     (Filmovi, Serije) same prolaze kroz svoje podstablo. */
  async function osvjeziSlike() {
    osvjezavam = true
    try {
      osvjezeno = await refreshAllImages((ukupno) => (osvjezeno = ukupno))
    } catch (greska) {
      toast('err', `${t('common.error')}: ${greska?.message ?? greska}`)
    } finally {
      osvjezavam = false
    }
  }

  // Restart servisa ide kroz zajedničko stanje (store.svelte.js): ono čeka
  // da se server vrati, umjesto slijepog osvježavanja nakon fiksnog vremena.
  function restartuj() {
    restartServer()
  }

  const online = $derived(store.logSocket === 'open')
</script>

<aside class="sidebar">
  <div class="brand">
    <span class="logo"><img src="/icon-48.png" alt="Rustiio" /></span>
    <span>
      <!-- Naziv proizvoda se ne prevodi; ključ „app“ je rječnik, ne tekst, pa se ispisivalo [object Object]. -->
      <span class="name">Rustiio</span><br />
      <span class="ver">{store.status?.version ? `v${store.status.version}` : '—'}</span>
    </span>
  </div>

  <nav class="nav">
    {#each TABS as item}
      <button class="nav-item" class:active={tab === item.id} onclick={() => ontab(item.id)}>
        <span class="ico"><Icon name={item.id} /></span>
        {t(`nav.${item.id}`)}
      </button>
    {/each}
  </nav>

  <div class="foot">
    <div class="row tight">
      <span class="dot" class:off={!online}></span>
      <span class="grow small dim">{online ? (t('side.live_log_connected')) : (t('side.log_disconnected'))}</span>
    </div>
    <div class="row tight">
      <span class="small dim">{t('side.server')}</span>
      <span class="grow right small num">{uptime(store.status?.uptime_secs)}</span>
    </div>
    <div class="row tight">
      <span class="small dim">{t('side.items')}</span>
      <span class="grow right small num">{store.status?.items ?? '—'}</span>
    </div>

    <label class="foot-field">
      <span class="tiny faint">{t('common.language')}</span>
      <select
        class="select small"
        aria-label={t('common.language')}
        value={i18n.choice}
        onchange={(event) => {
          setLocale(event.currentTarget.value)
          onlanguage?.(event.currentTarget.value)
        }}
      >
        {#each languages as language}
          <option value={language.id}>{language.label()}</option>
        {/each}
      </select>
    </label>

    <button class="btn" title={t('common.refresh_images_hint')} onclick={osvjeziSlike} disabled={osvjezavam}>
      <Icon name="image" size={14} />
      {osvjezavam ? t('common.refresh_images_working') : t('common.refresh_images')}
    </button>
    {#if osvjezeno > 0}
      <div class="tiny faint">{t('common.refresh_images_done')}: {osvjezeno}</div>
    {/if}
    <button class="btn scan" title={t('common.scan_hint')} onclick={rescan}>
      <Icon name="refresh" size={14} /> {t('common.scan')}
    </button>
    <button class="btn ghost" title={t('common.restart_hint')} onclick={restartuj}>
      <Icon name="power" size={14} /> {t('common.restart')}
    </button>
    <div class="tiny faint mono foot-url" title={store.status?.base_url}>{store.status?.base_url ?? ''}</div>
  </div>
</aside>

<style>
  .foot-field { display: flex; flex-direction: column; gap: 4px; margin-top: 10px; }
  .foot-url { margin-top: 8px; word-break: break-all; }
</style>
