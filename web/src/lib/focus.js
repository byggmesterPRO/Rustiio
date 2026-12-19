// Fokus unutar modala: prvi element dobije fokus, Tab ne izlazi van dijaloga,
// pozadina se ne skroluje, a na zatvaranje se fokus vraca gde je bio.
export function trapFocus(node) {
  const selector =
    'button:not([disabled]), [href], input:not([disabled]), select:not([disabled]), textarea:not([disabled]), [tabindex]:not([tabindex="-1"])'
  const list = () => [...node.querySelectorAll(selector)].filter((el) => el.offsetParent !== null)
  const onKey = (event) => {
    if (event.key !== 'Tab') return
    const items = list()
    if (!items.length) return
    const first = items[0]
    const last = items[items.length - 1]
    if (event.shiftKey && document.activeElement === first) {
      event.preventDefault()
      last.focus()
    } else if (!event.shiftKey && document.activeElement === last) {
      event.preventDefault()
      first.focus()
    }
  }
  const previous = document.activeElement
  const oldOverflow = document.body.style.overflow
  document.body.style.overflow = 'hidden'
  node.setAttribute('tabindex', '-1')
  node.addEventListener('keydown', onKey)
  queueMicrotask(() => (list()[0] ?? node).focus())
  return {
    destroy() {
      node.removeEventListener('keydown', onKey)
      document.body.style.overflow = oldOverflow
      if (previous && typeof previous.focus === 'function') previous.focus()
    },
  }
}
