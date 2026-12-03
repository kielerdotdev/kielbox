import { useQueryClient, type QueryClient } from '@tanstack/react-query'
import { createRootRouteWithContext, HeadContent, Link, Outlet, Scripts } from '@tanstack/react-router'
import { Brand } from '../components/Brand'
import { useEffect, useState, type ReactNode } from 'react'
import { ToastProvider } from '../components/ui/toast'
import { TooltipProvider } from '../components/ui/tooltip'
import { getMe } from '../functions/me'
import { ACCESS_EVENT, ACCESS_REQUIRED } from '../lib/access-session'
import { clearShareDrafts } from '../lib/share-draft'
import { Button } from '../components/ui/button'
import appCss from '../styles.css?url'

export const Route = createRootRouteWithContext<{ queryClient: QueryClient }>()({
  head: () => ({
    meta: [
      { charSet: 'utf-8' },
      { name: 'viewport', content: 'width=device-width, initial-scale=1' },
      { name: 'robots', content: 'noindex,nofollow' },
      { title: 'Kielbox Cloud' },
    ],
    links: [{ rel: 'stylesheet', href: appCss }],
  }),
  loader: () => getMe(),
  shellComponent: RootDocument,
  component: RootLayout,
})

function RootDocument({ children }: { children: ReactNode }) {
  return (
    <html lang="en">
      <head>
        <HeadContent />
      </head>
      <body>
        {children}
        <Scripts />
      </body>
    </html>
  )
}

function RootLayout() {
  const me = Route.useLoaderData()
  const queryClient = useQueryClient()
  const [accessRequired, setAccessRequired] = useState(false)
  useEffect(() => {
    const show = () => {
      clearShareDrafts(queryClient)
      setAccessRequired(true)
    }
    window.addEventListener(ACCESS_EVENT, show)
    return () => window.removeEventListener(ACCESS_EVENT, show)
  }, [queryClient])
  return (
    <div id="app-root">
      <TooltipProvider>
        <ToastProvider>
          <a className="skip-link" href="#main-content">Skip to content</a>
          <header className="app-header">
            <Link to="/" className="brand-link">
              <Brand />
            </Link>
            <span className="app-identity" title={me.identity} data-testid="identity">
              {me.identity}
            </span>
          </header>
          <main id="main-content" tabIndex={-1} className="app-main">
            {accessRequired ? <div className="access-banner" role="status"><p>{ACCESS_REQUIRED}</p><Button onClick={() => window.location.reload()}>Continue to sign in</Button></div> : null}
            <Outlet />
          </main>
        </ToastProvider>
      </TooltipProvider>
    </div>
  )
}
