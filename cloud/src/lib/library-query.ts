import { infiniteQueryOptions, type InfiniteData, type QueryClient } from '@tanstack/react-query'
import { listItems } from '../functions/items'
import type { ItemJson } from '../functions/types'
import type { Kind } from './format'

export type LibrarySearch = { q?: string; kind?: Kind; favorite?: boolean; cursor?: string }
type LibraryPage = Awaited<ReturnType<typeof listItems>>
const libraryKey = ['items'] as const

export function libraryQuery(search: LibrarySearch) {
  const { q, kind, favorite, cursor } = search
  return infiniteQueryOptions({
    queryKey: [...libraryKey, q ?? '', kind ?? '', favorite ?? false, cursor ?? ''] as const,
    queryFn: ({ pageParam, signal }) => listItems({ data: { q, kind, favorite, cursor: pageParam }, signal }),
    initialPageParam: cursor,
    getNextPageParam: (last) => last.next_cursor ?? undefined,
  })
}

export async function changeCachedItem(client: QueryClient, id: string, item?: ItemJson) {
  await client.cancelQueries({ queryKey: libraryKey })
  for (const [key, value] of client.getQueriesData<InfiniteData<LibraryPage>>({ queryKey: libraryKey })) {
    if (!value) continue
    const favoritesOnly = key[3] === true
    client.setQueryData(key, {
      ...value,
      pages: value.pages.map((page) => ({
        ...page,
        items: page.items.flatMap((entry) => entry.id !== id
          ? [entry]
          : item && (!favoritesOnly || item.favorite) ? [item] : []),
      })),
    })
  }
  // Refetch membership once when a library view is next activated.
  void client.invalidateQueries({ queryKey: libraryKey, refetchType: 'none' })
}
