import { useEffect, useState } from 'react';
import type { Health } from './bindings/Health';

export default function App() {
  const [health, setHealth] = useState<Health | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    fetch('/api/health')
      .then((response) => response.json() as Promise<Health>)
      .then(setHealth)
      .catch((cause: unknown) => setError(String(cause)));
  }, []);

  return (
    <main className="mx-auto flex min-h-screen max-w-xl flex-col justify-center gap-6 p-8">
      <div>
        <h1 className="text-3xl font-semibold">Икар</h1>
        <p className="mt-1 text-neutral-400">Скелет стека: Rust, PostgreSQL и React.</p>
      </div>

      <section className="rounded-lg border border-neutral-800 p-4 font-mono text-sm">
        {health === null && error === null && <p className="text-neutral-500">проверяю сервис…</p>}
        {error !== null && <p className="text-red-400">{error}</p>}
        {health !== null && (
          <dl className="grid grid-cols-[auto_1fr] gap-x-4 gap-y-1">
            <dt className="text-neutral-500">версия</dt>
            <dd>{health.version}</dd>
            <dt className="text-neutral-500">база</dt>
            <dd className={health.db ? 'text-emerald-400' : 'text-red-400'}>
              {health.db ? 'на связи' : 'недоступна'}
            </dd>
          </dl>
        )}
      </section>
    </main>
  );
}
