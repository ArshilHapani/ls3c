import { Show, createSignal } from "solid-js";
import { login } from "../api";

interface LoginViewProps {
  initialError?: string;
  onSuccess: () => void;
}

export function LoginView(props: LoginViewProps) {
  const [username, setUsername] = createSignal("");
  const [password, setPassword] = createSignal("");
  const [error, setError] = createSignal(props.initialError || "");
  const [busy, setBusy] = createSignal(false);

  async function handleSubmit(e: SubmitEvent) {
    e.preventDefault();
    setError("");
    setBusy(true);
    try {
      await login(username().trim(), password());
      props.onSuccess();
    } catch (err) {
      setError(err instanceof Error ? err.message : "Login failed");
    } finally {
      setBusy(false);
    }
  }

  return (
    <div class="center-box">
      <div class="login-brand">
        <img src="/logo.png" alt="ls3c logo" />
        <div>
          <h2>Sign In</h2>
          <p class="login-sub">Access your S3-compatible storage</p>
        </div>
      </div>
      <form onSubmit={handleSubmit}>
        <div class="field">
          <label for="loginUser">Username</label>
          <input
            id="loginUser"
            autocomplete="username"
            required
            value={username()}
            onInput={(e) => setUsername(e.currentTarget.value)}
          />
        </div>
        <div class="field">
          <label for="loginPass">Password</label>
          <input
            id="loginPass"
            type="password"
            autocomplete="current-password"
            required
            value={password()}
            onInput={(e) => setPassword(e.currentTarget.value)}
          />
        </div>
        <Show when={error()}>
          <div class="error-msg">{error()}</div>
        </Show>
        <button type="submit" class="primary" style={{ width: "100%" }} disabled={busy()}>
          {busy() ? "Signing in..." : "Sign In"}
        </button>
      </form>
    </div>
  );
}
