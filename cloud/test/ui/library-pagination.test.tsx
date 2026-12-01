import { isValidElement, type ReactElement, type ReactNode } from 'react'
import { afterEach, expect, it, vi } from 'vitest'
import { FilterChips } from '../../src/components/FilterChips'
import { Grid } from '../../src/components/Grid'
import { Button } from '../../src/components/ui/button'
import { Input } from '../../src/components/ui/field'
import { Route } from '../../src/routes/index'

const { effects, first, listItems, navigate, search } = vi.hoisted(() => ({
  effects: [] as (() => void | (() => void))[],
  first: { items: [{ id: 'a', title: 'First capture' }], next_cursor: 'page-two' },
  listItems: vi.fn(),
  navigate: vi.fn(),
  search: { q: 'race', kind: 'clip', favorite: true },
}))

vi.mock('../../src/functions/items', () => ({ listItems }))
vi.mock('../../src/components/Grid', () => ({ Grid: () => null, SkeletonGrid: () => null }))
vi.mock('@tanstack/react-router', () => ({
  createFileRoute: () => (options: unknown) => ({
    options,
    useSearch: () => search,
    useLoaderData: () => first,
  }),
  useNavigate: () => navigate,
}))
vi.mock('react', async (importOriginal) => ({
  ...await importOriginal<typeof import('react')>(),
  useEffect: (effect: () => void | (() => void)) => effects.push(effect),
  useRef: () => ({ current: {} }),
  useState: (initial: unknown) => [initial, vi.fn()],
}))
vi.mock('@tanstack/react-query', async (importOriginal) => {
  const { InfiniteQueryObserver, QueryClient } = await importOriginal<typeof import('@tanstack/react-query')>()
  const client = new QueryClient({ defaultOptions: { queries: { retry: false, gcTime: Infinity } } })
  return {
    useInfiniteQuery: (options: ConstructorParameters<typeof InfiniteQueryObserver>[1]) =>
      new InfiniteQueryObserver(client, options).getCurrentResult(),
  }
})

type Element = ReactElement<Record<string, unknown> & { children?: ReactNode }>

function elements(node: ReactNode): Element[] {
  if (Array.isArray(node)) return node.flatMap(elements)
  if (!isValidElement<Element['props']>(node)) return []
  return [node, ...elements(node.props.children)]
}

afterEach(() => vi.unstubAllGlobals())

it('keeps the filtered grid on a pagination error and retries only the failed cursor', async () => {
  listItems.mockRejectedValueOnce(new Error('page two failed')).mockResolvedValueOnce({
    items: [{ id: 'a', title: 'Duplicate' }, { id: 'b', title: 'Second capture' }],
    next_cursor: null,
  })

  let intersect: (() => void) | undefined
  vi.stubGlobal('IntersectionObserver', class {
    constructor(callback: IntersectionObserverCallback) {
      intersect = () => callback([{ isIntersecting: true } as IntersectionObserverEntry], this as unknown as IntersectionObserver)
    }
    observe() {}
    disconnect() { intersect = undefined }
  })
  const Library = Route.options.component!
  let cleanups: (() => void)[] = []
  function render() {
    cleanups.forEach((cleanup) => cleanup())
    const tree = elements(Library({}))
    cleanups = effects.splice(0).flatMap((effect) => {
      const cleanup = effect()
      return cleanup ? [cleanup] : []
    })
    return tree
  }
  const grid = (tree: Element[]) => tree.find((node) => node.type === Grid)
  const alert = (tree: Element[]) => tree.find((node) => node.props.role === 'alert')

  expect(grid(render())?.props.items).toEqual(first.items)
  expect(intersect).toBeTypeOf('function')
  intersect?.()

  let failed: Element[] = []
  await vi.waitFor(() => {
    failed = render()
    expect(alert(failed)?.props.children).toBe("Couldn't load more captures.")
  })
  expect(grid(failed)?.props.items).toEqual(first.items)
  expect(failed.find((node) => node.type === Input)?.props.value).toBe(search.q)
  expect(failed.find((node) => node.type === FilterChips)?.props.value).toBe('favorites')
  expect(intersect).toBeUndefined()
  expect(listItems).toHaveBeenCalledTimes(1)

  const retry = failed.find((node) => node.type === Button && node.props.children === 'Try again')
  const onRetry = retry?.props.onClick
  expect(onRetry).toBeTypeOf('function')
  if (typeof onRetry !== 'function') throw new Error('Missing pagination retry handler')
  onRetry()
  await vi.waitFor(() => {
    const recovered = render()
    expect(alert(recovered)).toBeUndefined()
    expect(grid(recovered)?.props.items).toEqual([...first.items, { id: 'b', title: 'Second capture' }])
  })
  expect(listItems.mock.calls).toEqual([
    [{ data: { ...search, cursor: first.next_cursor } }],
    [{ data: { ...search, cursor: first.next_cursor } }],
  ])
  expect(navigate).not.toHaveBeenCalled()
})

it('keeps the route error and retry for a failed first load', () => {
  const reset = vi.fn()
  const ErrorComponent = Route.options.errorComponent
  if (typeof ErrorComponent !== 'function') throw new Error('Missing library error component')
  const tree = elements(ErrorComponent({ error: new Error('offline'), reset }))
  expect(tree.find((node) => node.type === 'h1')?.props.children).toBe("Couldn't load your library")
  expect(tree.find((node) => node.type === Button)?.props.onClick).toBe(reset)
  expect(tree.some((node) => node.type === Grid)).toBe(false)
})
