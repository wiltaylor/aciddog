// App-wide auth state. Holds the JWT (mirrored to localStorage via the client)
// and exposes login/logout. Wires the client's 401 handler to logout so an
// expired token drops the user back to the login screen automatically.

import {
  createContext,
  createSignal,
  onMount,
  useContext,
  type Accessor,
  type JSX,
} from 'solid-js';

import {
  authEnabled,
  getAuthToken,
  login as apiLogin,
  setAuthToken,
  setUnauthorizedHandler,
} from '../api/client';

interface AuthContextValue {
  token: Accessor<string | null>;
  login: (user: string, pass: string) => Promise<void>;
  logout: () => void;
}

const AuthContext = createContext<AuthContextValue>();

// Sentinel for forge-server's auth-disabled mode: the app treats it as signed
// in, but nothing is stored in the client (requests/sockets go tokenless).
const OPEN_MODE = 'open-mode';

export function AuthProvider(props: { children: JSX.Element }) {
  const [token, setToken] = createSignal<string | null>(getAuthToken());

  const logout = () => {
    setAuthToken(null);
    setToken(null);
  };

  const login = async (user: string, pass: string) => {
    // The client façade stores the token + expiry and mints the /preview cookie.
    const { token: t } = await apiLogin(user, pass);
    setToken(t);
  };

  onMount(() => {
    setUnauthorizedHandler(logout);
    // With no FORGE_JWT_SECRET the server is open — skip the login screen.
    if (!token()) {
      void authEnabled()
        .then((enabled) => {
          if (!enabled) setToken(OPEN_MODE);
        })
        .catch(() => {});
    }
  });

  return (
    <AuthContext.Provider value={{ token, login, logout }}>{props.children}</AuthContext.Provider>
  );
}

export function useAuth(): AuthContextValue {
  const ctx = useContext(AuthContext);
  if (!ctx) throw new Error('useAuth must be used within AuthProvider');
  return ctx;
}
