<script>
  /* Outline ikone (stroke, bez ispune).
     PRAVILO: SVG se pise kao pravi elementi, nikad kroz {@html} — innerHTML
     ubaci <path>/<rect> u HTML namespace i Safari ih tada ne nacrta. */
  let { name, size = 16 } = $props()
</script>

<svg width={size} height={size} viewBox="0 0 24 24" fill="none" stroke="currentColor"
  stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
  {#if name === 'dashboard'}
    <path d="m12 14 4-4"/><path d="M3.34 19a10 10 0 1 1 17.32 0"/>
    {:else if name === 'library'}
    <rect x="3" y="3" width="18" height="18" rx="2"/><path d="M3 12h18"/><path d="M7 3v18"/><path d="M17 3v18"/>
    {:else if name === 'devices'}
    <rect x="2" y="5" width="20" height="14" rx="2"/><path d="m8 2 4 3 4-3"/>
    {:else if name === 'logs'}
    <path d="M8 6h13M8 12h13M8 18h13M3 6h.01M3 12h.01M3 18h.01"/>
    {:else if name === 'settings'}
    <path d="M12 15a3 3 0 1 0 0-6 3 3 0 0 0 0 6z"/><path d="M19.4 15a1.65 1.65 0 0 0 .33 1.82l.06.06a2 2 0 1 1-2.83 2.83l-.06-.06a1.65 1.65 0 0 0-1.82-.33 1.65 1.65 0 0 0-1 1.51V21a2 2 0 1 1-4 0v-.09A1.65 1.65 0 0 0 9 19.4a1.65 1.65 0 0 0-1.82.33l-.06.06a2 2 0 1 1-2.83-2.83l.06-.06A1.65 1.65 0 0 0 4.6 15a1.65 1.65 0 0 0-1.51-1H3a2 2 0 1 1 0-4h.09A1.65 1.65 0 0 0 4.6 9a1.65 1.65 0 0 0-.33-1.82l-.06-.06a2 2 0 1 1 2.83-2.83l.06.06A1.65 1.65 0 0 0 9 4.6a1.65 1.65 0 0 0 1-1.51V3a2 2 0 1 1 4 0v.09a1.65 1.65 0 0 0 1 1.51 1.65 1.65 0 0 0 1.82-.33l.06-.06a2 2 0 1 1 2.83 2.83l-.06.06A1.65 1.65 0 0 0 19.4 9v0a1.65 1.65 0 0 0 1.51 1H21a2 2 0 1 1 0 4h-.09a1.65 1.65 0 0 0-1.51 1z"/>
    {:else if name === 'server'}
    <rect x="2" y="3" width="20" height="8" rx="2"/><rect x="2" y="13" width="20" height="8" rx="2"/><path d="M6 7h.01M6 17h.01"/>
    {:else if name === 'transcode'}
    <rect x="6" y="6" width="12" height="12" rx="2"/><rect x="10" y="10" width="4" height="4"/><path d="M12 2v4M12 18v4M2 12h4M18 12h4"/>
    {:else if name === 'profiles'}
    <rect x="2" y="5" width="20" height="14" rx="2"/><path d="m8 2 4 3 4-3"/>
    {:else if name === 'network'}
    <circle cx="12" cy="12" r="9"/><path d="M3 12h18"/><path d="M12 3c2.5 2.5 4 5.6 4 9s-1.5 6.5-4 9c-2.5-2.5-4-5.6-4-9s1.5-6.5 4-9z"/>
    {:else if name === 'ui'}
    <path d="M21 4h-7M10 4H3M21 12h-9M8 12H3M21 20h-5M12 20H3"/><path d="M14 2v4M8 10v4M16 18v4"/>
    {:else if name === 'folder'}
    <path d="M4 20h16a2 2 0 0 0 2-2V8a2 2 0 0 0-2-2h-7.9a2 2 0 0 1-1.69-.9L9.6 3.9A2 2 0 0 0 7.93 3H4a2 2 0 0 0-2 2v13c0 1.1.9 2 2 2z"/>
    {:else if name === 'lock'}
    <rect x="4" y="10" width="16" height="10" rx="2"/><path d="M8 10V7a4 4 0 0 1 8 0v3"/>
    {:else if name === 'code'}
    <path d="m16 18 6-6-6-6"/><path d="m8 6-6 6 6 6"/>
    {:else if name === 'trash'}
    <path d="M3 6h18"/><path d="M19 6l-1 13.5A2.5 2.5 0 0 1 15.5 22h-7A2.5 2.5 0 0 1 6 19.5L5 6"/><path d="M10 11v6M14 11v6"/><path d="M9 6V4.5A1.5 1.5 0 0 1 10.5 3h3A1.5 1.5 0 0 1 15 4.5V6"/>
    {:else if name === 'image'}
    <path d="M16 5h6M19 2v6" />
    <path d="M21 11.5V19a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h7.5" />
    <circle cx="9" cy="9" r="2" />
    <path d="m21 15-3.1-3.1a2 2 0 0 0-2.8 0L6 21" />
    {:else if name === 'grip'}
    <path d="M9 5h.01M9 12h.01M9 19h.01M15 5h.01M15 12h.01M15 19h.01" />
    {:else if name === 'chevron-down'}
    <path d="m6 9 6 6 6-6" />
    {:else if name === 'chevron-right'}
    <path d="m9 6 6 6-6 6" />
    {:else if name === 'arrow-right'}
    <path d="M5 12h14" /><path d="m13 6 6 6-6 6" />
    {:else if name === 'plus'}
    <path d="M12 5v14M5 12h14" />
    {:else if name === 'close'}
    <path d="m6 6 12 12M18 6 6 18" />
    {:else if name === 'check'}
    <path d="m4 12 5 5L20 6" />
    {:else if name === 'refresh'}
    <path d="M21 12a9 9 0 1 1-3-6.7" /><path d="M21 4v5h-5" />
    {:else if name === 'power'}
    <path d="M12 3v9" /><path d="M18.4 6.6a9 9 0 1 1-12.8 0" />
  {/if}
</svg>
