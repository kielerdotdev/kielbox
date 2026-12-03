import { isValidElement, type ReactElement, type ReactNode } from 'react'
import { afterEach, beforeEach, expect, it, vi } from 'vitest'
import { FilterChips } from '../../src/components/FilterChips'
import { Grid } from '../../src/components/Grid'
import { Button } from '../../src/components/ui/button'
import { Input } from '../../src/components/ui/field'
import { Route } from '../../src/routes/index'

const { effects, first, hooks, listItems, navigate, search, updateDraft } = vi.hoisted(() => ({
  effects: [] as (() => void | (() => void))[],
  first: { items: [{ id: 'a', title: 'First capture' }], next_cursor: 'page-two' },
  hooks: { index: 0, refs: [] as { current: unknown }[] },
  listItems: vi.fn(),
  navigate: vi.fn(),
  search: { q: 'race', kind: 'clip', favorite: true },
  updateDraft: vi.fn(),
}))

vi.mock('../../src/functions/items', () => ({ listItems }))
vi.mock('../../src/components/Grid', () => ({ Grid: () => null, SkeletonGrid: () => null }))
vi.mock('@tanstack/react-router', () => ({
  createFileRoute: () => (options: unknown) => ({
    options,
    useSearch: () => search,
    useLoaderData: () => ({ data: { pages: [first], pageParams: [undefined] }, updatedAt: Date.now() }),
  }),
  useNavigate: () => navigate,
  useRouter: () => ({ invalidate: async () => ({}) }),
}))
vi.mock('react', async (importOriginal) => ({
  ...await importOriginal<typeof import('react')>(),
  useEffect: (effect: () => void | (() => void)) => effects.push(effect),
  useMemo: (getValue: () => unknown) => getValue(),
  useRef: (initial: unknown) => hooks.refs[hooks.index++] ??= { current: initial ?? {} },
  useState: (initial: unknown) => [initial, updateDraft],
}))
vi.mock('@tanstack/react-query', async (importOriginal) => {
  const { infiniteQueryOptions, InfiniteQueryObserver, QueryClient } = await importOriginal<typeof import('@tanstack/react-query')>()
  const client = new QueryClient({ defaultOptions: { queries: { retry: false, gcTime: Infinity } } })
  return {
    infiniteQueryOptions,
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

beforeEach(() => {
  hooks.refs.length = 0
  hooks.index = 0
  effects.length = 0
  navigate.mockClear()
  updateDraft.mockClear()
  search.q = 'race'
})

afterEach(() => {
  vi.useRealTimers()
  vi.unstubAllGlobals()
})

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
  vi.stubGlobal('window', { addEventListener() {}, removeEventListener() {} })
  const Library = Route.options.component!
  let cleanups: (() => void)[] = []
  function render() {
    cleanups.forEach((cleanup) => cleanup())
    hooks.index = 0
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
    [{ data: { ...search, cursor: first.next_cursor }, signal: expect.any(AbortSignal) }],
    [{ data: { ...search, cursor: first.next_cursor }, signal: expect.any(AbortSignal) }],
  ])
  expect(navigate).not.toHaveBeenCalled()
})

it('keeps new typing when its previous debounced search arrives', () => {
  vi.useFakeTimers()
  const Library = Route.options.component!
  const render = () => {
    hooks.index = 0
    effects.length = 0
    const tree = elements(Library({}))
    effects[0]!() // Apply the URL-to-draft sync effect.
    return tree
  }
  const onChange = render().find((node) => node.type === Input)?.props.onChange
  if (typeof onChange !== 'function') throw new Error('Missing search change handler')
  onChange({ target: { value: 'race old' } })
  vi.advanceTimersByTime(250)
  expect(navigate).toHaveBeenCalledOnce()

  onChange({ target: { value: 'race new' } })
  search.q = 'race old'
  render()
  expect(updateDraft).toHaveBeenLastCalledWith('race new')
  vi.advanceTimersByTime(250)
  expect(navigate).toHaveBeenCalledTimes(2)
  const latest = navigate.mock.lastCall?.[0]
  expect(latest?.search({ kind: 'clip' })).toEqual({ q: 'race new', kind: 'clip', cursor: undefined })
})

it('invalidates the loader before resetting a failed first load', async () => {
  const reset = vi.fn()
  const ErrorComponent = Route.options.errorComponent
  if (typeof ErrorComponent !== 'function') throw new Error('Missing library error component')
  const tree = elements(ErrorComponent({ error: new Error('offline'), reset }))
  expect(tree.find((node) => node.type === 'h1')?.props.children).toBe("Couldn't load your library")
  const onClick = tree.find((node) => node.type === Button)?.props.onClick
  expect(typeof onClick).toBe('function')
  if (typeof onClick === 'function') onClick()
  await vi.waitFor(() => expect(reset).toHaveBeenCalledOnce())
  expect(tree.some((node) => node.type === Grid)).toBe(false)
})
