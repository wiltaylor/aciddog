import { createSignal, Show } from 'solid-js';
import { LogIn, Lock, User, SquareTerminal } from 'lucide-solid';

import { Button, Card, Input } from '../forge/ui';
import { useAuth } from '../auth/AuthProvider';

export default function Login() {
  const auth = useAuth();
  const [user, setUser] = createSignal('');
  const [pass, setPass] = createSignal('');
  const [error, setError] = createSignal<string | null>(null);
  const [busy, setBusy] = createSignal(false);

  const submit = async (e: Event) => {
    e.preventDefault();
    setError(null);
    setBusy(true);
    try {
      await auth.login(user(), pass());
    } catch (err) {
      setError(err instanceof Error ? err.message : 'Login failed');
    } finally {
      setBusy(false);
    }
  };

  return (
    <div class="login-wrap">
      <form class="login-card" onSubmit={submit}>
        <div class="login-brand">
          <SquareTerminal size={22} strokeWidth={1.5} />
          <span>Terrarium</span>
        </div>
        <Card>
          <div class="login-fields">
            <Input
              label="Username"
              icon={User}
              value={user()}
              onInput={(e: InputEvent) => setUser((e.currentTarget as HTMLInputElement).value)}
              autocomplete="username"
              autofocus
            />
            <Input
              label="Password"
              icon={Lock}
              type="password"
              value={pass()}
              onInput={(e: InputEvent) => setPass((e.currentTarget as HTMLInputElement).value)}
              autocomplete="current-password"
            />
            <Show when={error()}>
              <div class="login-error">{error()}</div>
            </Show>
            <Button
              variant="primary"
              icon={LogIn}
              type="submit"
              disabled={busy()}
              class="login-submit"
            >
              {busy() ? 'Signing in…' : 'Sign in'}
            </Button>
          </div>
        </Card>
        <p class="login-hint">Sign in to view and drive your herdr session.</p>
      </form>
    </div>
  );
}
