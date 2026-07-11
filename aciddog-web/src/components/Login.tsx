import { createSignal, Show } from 'solid-js';
import { LogIn, Lock, User, SquareTerminal } from 'lucide-solid';

import { Button, Card, Input } from '@forge/ui';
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
      // Clear the live password field while the SPA request is pending. In
      // Firefox, leaving a populated password control to be unmounted after
      // an async login can leave 1Password's save/update transaction pending.
      const pending = auth.login(user(), pass());
      setPass('');
      await pending;
    } catch (err) {
      setError(err instanceof Error ? err.message : 'Login failed');
    } finally {
      setBusy(false);
    }
  };

  return (
    <div class="login-wrap">
      <form id="aciddog-login" class="login-card" autocomplete="on" onSubmit={submit}>
        <div class="login-brand">
          <SquareTerminal size={22} strokeWidth={1.5} />
          <span>aciddog</span>
        </div>
        <Card>
          <div class="login-fields">
            <Input
              label="Username"
              id="aciddog-username"
              name="username"
              icon={User}
              value={user()}
              onInput={(e: InputEvent) => setUser((e.currentTarget as HTMLInputElement).value)}
              autocomplete="username"
              autofocus
            />
            <Input
              label="Password"
              id="aciddog-password"
              name="password"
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
              id="aciddog-login-submit"
            >
              {busy() ? 'Signing in…' : 'Sign in'}
            </Button>
          </div>
        </Card>
        <p class="login-hint">Sign in to open your workspaces.</p>
      </form>
    </div>
  );
}
