import { useInfiniteQuery } from '@tanstack/react-query'
import { createFileRoute, Link, useNavigate, useRouter } from '@tanstack/react-router'
import { Search, Library as LibraryIcon, CircleAlert } from 'lucide-react'
import { useEffect, useMemo, useRef, useState } from 'react'
import { FilterChips, filterOf, searchOf } from '../components/FilterChips'
import { Grid, SkeletonGrid } from '../components/Grid'
import { Button } from '../components/ui/button'
import { Input } from '../components/ui/field'
import { libraryQuery } from '../lib/library-query'
import { ACCESS_REQUIRED } from '../lib/access-session'
import { librarySearchSchema, MAX_SEARCH_LENGTH } from '../lib/contracts'

const PAGES_PER_SECTION = 3

export const Route = createFileRoute('/')({
  validateSearch: librarySearchSchema,
  loaderDeps: ({ search }) => search,
  loader: async ({ context, deps }) => {
    // The browser keeps the search form mounted and lets this same query own
    // navigation loading and retry. SSR only transfers the initial page.
    if (typeof window !== 'undefined') return null
    const options = libraryQuery(deps)
    const data = await context.queryClient.fetchInfiniteQuery(options)
    return { data, updatedAt: context.queryClient.getQueryState(options.queryKey)?.dataUpdatedAt }
  },
  component: Library,
  pendingComponent: () => <div className="library-page"><div className="library-toolbar"><h1>Library</h1></div><SkeletonGrid /></div>,
  errorComponent: LibraryError,
})

function LibraryError({ error, reset }: { error: unknown; reset: () => void }) {
  const router = useRouter()
  const expired = error instanceof Error && error.message === ACCESS_REQUIRED
  return (
    <div className="library-empty" role="alert">
      <CircleAlert size={28} aria-hidden />
      <h1>{expired ? 'Sign in again' : "Couldn't load your library"}</h1>
      <p>{expired ? ACCESS_REQUIRED : 'The library did not respond. Check your connection and try again.'}</p>
      <Button onClick={() => {
        if (expired) window.location.reload()
        else void router.invalidate().finally(reset)
      }}>{expired ? 'Continue to sign in' : 'Try again'}</Button>
    </div>
  )
}

function Library() {
  const search = Route.useSearch()
  const first = Route.useLoaderData()
  const navigate = useNavigate({ from: Route.fullPath })
  const router = useRouter()
  const [text, setText] = useState(search.q ?? '')
  const searchTimer = useRef<ReturnType<typeof setTimeout>>(undefined)
  const submittedSearches = useRef(new Set<string>())
  const cancelSearchTimer = () => clearTimeout(searchTimer.current)
  useEffect(() => {
    const q = search.q ?? ''
    // Slow loader results for our own navigation must not replace a newer draft.
    if (!submittedSearches.current.delete(q)) {
      cancelSearchTimer()
      setText(q)
    }
  }, [search.q])
  useEffect(() => {
    const restore = () => {
      cancelSearchTimer()
      submittedSearches.current.clear()
      const restored = librarySearchSchema.parse(router.options.parseSearch(window.location.search))
      setText(restored.q ?? '')
    }
    window.addEventListener('popstate', restore)
    return () => {
      cancelSearchTimer()
      window.removeEventListener('popstate', restore)
    }
  }, [router])
  const searchFor = (draft: string, replace: boolean) => {
    cancelSearchTimer()
    const q = draft.trim()
    if (q === (search.q ?? '') && !search.cursor && submittedSearches.current.size === 0) return
    // Bound the short-lived bookkeeping even during rapid typing on a slow network.
    if (submittedSearches.current.size >= 100) {
      const oldest = submittedSearches.current.values().next().value
      if (oldest !== undefined) submittedSearches.current.delete(oldest)
    }
    submittedSearches.current.add(q)
    void navigate({ search: (prev) => ({ ...prev, q: q || undefined, cursor: undefined }), replace })
  }
  const query = useInfiniteQuery({
    ...libraryQuery(search),
    initialData: first?.data,
    initialDataUpdatedAt: first?.updatedAt,
  })

  const { hasNextPage, isFetching, isFetchingNextPage, isFetchNextPageError, fetchNextPage } = query
  const canAppend = (query.data?.pages.length ?? 0) < PAGES_PER_SECTION
  const sentinel = useRef<HTMLDivElement>(null)
  useEffect(() => {
    const el = sentinel.current
    if (!el || !hasNextPage || !canAppend || isFetching || isFetchNextPageError ||
        typeof IntersectionObserver === 'undefined') return
    const io = new IntersectionObserver((entries) => {
      if (entries.some((e) => e.isIntersecting)) void fetchNextPage({ cancelRefetch: false })
    })
    io.observe(el)
    return () => io.disconnect()
  }, [hasNextPage, canAppend, isFetching, isFetchNextPageError, fetchNextPage])
  const pages = query.data?.pages
  const items = useMemo(() => {
    const seen = new Set<string>()
    return pages?.flatMap((page) => page.items.filter((item) => {
      if (seen.has(item.id)) return false
      seen.add(item.id)
      return true
    })) ?? []
  }, [pages])
  const nextSection = pages?.at(-1)?.next_cursor

  return (
    <div className="library-page">
      <div className="library-toolbar">
        <h1>Library</h1>
        <FilterChips
          value={filterOf(search.kind, search.favorite)}
          onChange={(f) =>
            void navigate({ search: (prev) => ({ q: prev.q, ...searchOf(f) }) })
          }
        />
        <form className="library-search" role="search" onSubmit={(event) => {
          event.preventDefault()
          searchFor(text, false)
        }}>
          <Input type="search" aria-label="Search library" placeholder="Search captures" value={text}
            maxLength={MAX_SEARCH_LENGTH} onChange={(event) => {
              const draft = event.target.value
              setText(draft)
              cancelSearchTimer()
              searchTimer.current = setTimeout(() => searchFor(draft, true), 250)
            }} />
          <Button type="submit" aria-label="Submit library search"><Search size={15} aria-hidden /></Button>
        </form>
      </div>

      {query.isLoadingError ? (
        <div className="library-empty" role="alert"><CircleAlert size={28} aria-hidden /><h2>Couldn't load your library</h2><p>Your captures are safe. Check your connection and try again.</p><Button onClick={() => void query.refetch()}>Try again</Button></div>
      ) : query.isPending ? (
        <SkeletonGrid />
      ) : items.length === 0 ? (
        <div className="library-empty">
          {search.q || search.kind || search.favorite ? <Search size={28} aria-hidden /> : <LibraryIcon size={28} aria-hidden />}
          <h2>{search.q || search.kind || search.favorite ? 'Nothing matches' : 'No captures yet'}</h2>
          <p>{search.q || search.kind || search.favorite ? 'Try another filter or search.' : 'Captures you upload from the Kielbox desktop app land here, newest first. Turn it on under Settings, then Cloud.'}</p>
          <div className="flex flex-wrap justify-center gap-2">
            {search.kind || search.favorite ? <Button onClick={() => void navigate({ search: { q: search.q } })}>Search all kinds</Button> : null}
            {search.q ? <Button variant="ghost" onClick={() => { setText(''); searchFor('', false) }}>Clear search</Button> : null}
          </div>
        </div>
      ) : (
        <Grid items={items} librarySearch={search} />
      )}
      {query.isRefetchError && !isFetchNextPageError ? (
        <div className="library-paging" role="status">
          <span>Couldn’t refresh captures. Showing the last loaded results.</span>
          <Button disabled={isFetching} onClick={() => void query.refetch()}>Refresh</Button>
        </div>
      ) : null}
      {/* Reserve the pagination row so a failed load cannot shrink the scroll range. */}
      {(hasNextPage || search.cursor) && (
        <nav className="library-paging" aria-label="Library pages">
          {search.cursor ? <Link to="/" search={{ ...search, cursor: undefined }} className="download-button">Newest captures</Link> : null}
          {hasNextPage && canAppend ? (
            <>
              {isFetchNextPageError && !isFetchingNextPage ? <span role="alert">Couldn't load more captures.</span> : null}
              <Button disabled={isFetching} onClick={() => void fetchNextPage({ cancelRefetch: false })}>
                {isFetchingNextPage ? 'Loading more captures…' : isFetchNextPageError ? 'Try again' : 'Load more captures'}
              </Button>
            </>
          ) : nextSection ? (
            <Link to="/" search={{ ...search, cursor: nextSection }} className="download-button">Older captures</Link>
          ) : null}
        </nav>
      )}
      <div ref={sentinel} aria-hidden className="h-px" />
    </div>
  )
}
