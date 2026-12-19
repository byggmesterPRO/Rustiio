<script>
  // Bento kartica: povlačenje za redoslijed (samo za hvataljku), povlačenje donjeg
  // ruba za širinu, skupljanje klikom. Sve tri stvari se pamte (lib/layout.svelte.js).
  import { onDestroy } from 'svelte'
  import { layout, move, setSpan, toggleCollapse, grid, effectiveSpan, stepUnits } from '../lib/layout.svelte.js'
  import { t } from '../lib/i18n.svelte.js'
  import Icon from './Icon.svelte'

  let { id, title, span = 4, collapsed = false, children, actions } = $props()

  /// Širina u stupcima **trenutne** mreže (spremljeno je u 12 stupaca).
  const width = $derived(effectiveSpan(span))

  let resizing = $state(false)
  let over = $state(false)

  function onDragStart(event) {
    layout.dragging = id
    event.dataTransfer.effectAllowed = 'move'
    event.dataTransfer.setData('text/plain', id)
    event.dataTransfer.setDragImage?.(event.currentTarget.closest('.card'), 12, 12)
  }

  function onDragOver(event) {
    if (!layout.dragging || layout.dragging === id) return
    event.preventDefault()
    over = true
  }

  function onDrop(event) {
    event.preventDefault()
    over = false
    move(layout.dragging, id)
    layout.dragging = null
  }

  /// Povlačenje donjeg ruba mijenja širinu u stupcima **trenutne** mreže.
  function startResize(event) {
    event.preventDefault()
    event.stopPropagation()
    const box = event.currentTarget.closest('.bento')
    if (!box) return
    const columns = grid.columns
    const styles = getComputedStyle(box)
    const gap = parseFloat(styles.columnGap) || 0
    const total = box.getBoundingClientRect().width
    const columnWidth = (total - gap * (columns - 1)) / columns
    const startX = event.clientX
    const startSpan = span
    const units = stepUnits()
    resizing = true

    const onMove = (moveEvent) => {
      const delta = moveEvent.clientX - startX
      const steps = Math.round(delta / (columnWidth + gap))
      setSpan(id, startSpan + steps * units)
    }
    const onUp = () => {
      resizing = false
      window.removeEventListener('pointermove', onMove)
      window.removeEventListener('pointerup', onUp)
      window.removeEventListener('pointercancel', onUp)
      window.removeEventListener('blur', onUp)
      activeResizeCleanup = null
    }
    activeResizeCleanup = onUp
    window.addEventListener('pointermove', onMove)
    window.addEventListener('pointerup', onUp)
    window.addEventListener('pointercancel', onUp)
    window.addEventListener('blur', onUp)
  }

  // Povlacenje u toku ne sme da ostavi slusaoce viset i posle unmount-a.
  let activeResizeCleanup = null
  onDestroy(() => activeResizeCleanup?.())
</script>

<div
  class="card"
  role="group"
  aria-label={title}
  class:dragging={layout.dragging === id}
  class:over
  class:collapsed
  style="--span: {width}"
  ondragover={onDragOver}
  ondragleave={() => (over = false)}
  ondrop={onDrop}
  ondragend={() => (layout.dragging = null)}
>
  <div class="card-head">
    <!-- Hvataljka je jedino mjesto koje povlači karticu; inače se označavanje teksta
         pretvaralo u premještanje kartice. -->
    <span
      class="grip"
      draggable="true"
      ondragstart={onDragStart}
      role="button"
      tabindex="-1"
      aria-label={t('card.move')}
      title={t('card.move_hint')}
    ><Icon name="grip" size={12} /></span>
    <span class="card-title">{title}</span>
    <span class="card-actions">
      {#if actions}{@render actions()}{/if}
      <button
        class="btn ghost"
        aria-label={t('card.collapse')}
        aria-expanded={!collapsed}
        title={t('card.collapse')}
        onclick={() => toggleCollapse(id)}
      ><Icon name={collapsed ? 'chevron-right' : 'chevron-down'} size={14} /></button>
    </span>
  </div>
  <div class="card-body">{@render children()}</div>
  <button
    class="resize"
    type="button"
    aria-label={`${t('card.width')} (${span}/12)`}
    title={t('card.width_hint')}
    onpointerdown={startResize}
    onkeydown={(event) => {
      if (event.key === 'ArrowLeft') { event.preventDefault(); setSpan(id, span - 1) }
      if (event.key === 'ArrowRight') { event.preventDefault(); setSpan(id, span + 1) }
    }}
  ><i></i></button>
</div>
