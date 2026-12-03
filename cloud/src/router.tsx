import { MutationCache, QueryCache, QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { createRouter, Link, useRouter, type ErrorComponentProps } from '@tanstack/react-router'
import { createIsomorphicFn } from '@tanstack/react-start'
import { getRequestHeader } from '@tanstack/react-start/server'
import { routeTree } from './routeTree.gen'
import { ACCESS_REQUIRED, reportAccessError } from './lib/access-session'
import { EXPLORER_NONCE_HEADER } from './lib/csp'
import { Button } from './components/ui/button'

const requestNonce = createIsomorphicFn()
  .server(() => getRequestHeader(EXPLORER_NONCE_HEADER))
  .client(() => document.querySelector<HTMLMetaElement>('meta[property="csp-nonce"]')?.content)

export function getRouter() {
  const queryClient = new QueryClient({
    queryCache: new QueryCache({ onError: reportAccessError }),
    mutationCache: new MutationCache({ onError: reportAccessError }),
    defaultOptions: { queries: { staleTime: 30_000, retry: false } },
  })
  return createRouter({
    routeTree,
    scrollRestoration: true,
    defaultPreload: 'intent',
    defaultPreloadStaleTime: 30_000,
    ssr: { nonce: requestNonce() },
    context: { queryClient },
    Wrap: ({ children }) => <QueryClientProvider client={queryClient}>{children}</QueryClientProvider>,
    defaultErrorComponent: RouteError,
    defaultNotFoundComponent: () => (
      <div className="mx-auto max-w-xl p-8">
        <h1 className="text-xl font-semibold">Not found</h1>
        <p className="mt-2 text-t2">That page does not exist.</p>
        <Link to="/" className="download-button mt-4">Back to library</Link>
      </div>
    ),
  })
}

function RouteError({ error, reset }: ErrorComponentProps) {
  const router = useRouter()
  const expired = error instanceof Error && error.message === ACCESS_REQUIRED
  const retry = () => {
    if (expired) window.location.reload()
    else void router.invalidate().finally(reset)
  }
  return (
    <div className="mx-auto max-w-xl p-8" role="alert">
      <h1 className="text-xl font-semibold">{expired ? 'Sign in again' : 'Something went wrong'}</h1>
      <p className="mt-2 text-t2">{expired ? ACCESS_REQUIRED : 'The library could not finish this request. Check your connection and try again.'}</p>
      <Button className="mt-4" onClick={retry}>{expired ? 'Continue to sign in' : 'Try again'}</Button>
    </div>
  )
}
declare module '@tanstack/react-router' {
  interface Register {
    router: ReturnType<typeof getRouter>
  }
}
