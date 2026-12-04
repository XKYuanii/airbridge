import React from 'react'
import { createRoot } from 'react-dom/client'
import './styles.css'
import { CapsuleApp } from './components/CapsuleApp'
import { DesktopApp } from './components/DesktopApp'
import { MobileDropApp } from './components/MobileDropApp'
import { isTauriDesktop } from './desktop'

function RootRouter() {
  const params = new URLSearchParams(window.location.search)
  const windowKind = params.get('window')
  const forceMobile =
    params.get('mode') === 'mobile' ||
    window.location.pathname === '/drop' ||
    window.location.pathname.startsWith('/drop/')

  if (windowKind === 'capsule') {
    return <CapsuleApp />
  }
  if (forceMobile || (!isTauriDesktop() && params.get('mode') !== 'desktop')) {
    return <MobileDropApp />
  }
  return <DesktopApp />
}

const container = document.getElementById('root')
if (container) {
  createRoot(container).render(
    <React.StrictMode>
      <RootRouter />
    </React.StrictMode>,
  )
}
