import { motion } from "motion/react";
import type React from "react";
import { useState } from "react";
import { authClient } from "../api/authClient";
import ParticleBackground from "../components/ParticleBackground";
import { PasswordInput } from "../components/PasswordInput";
import { SeedPhraseDisplay } from "../components/SeedPhraseDisplay";
import { FormError } from "../components/ui/FormError";
import { useAuth } from "../hooks/useAuth";

export const RegisterPage: React.FC = () => {
  const [email, setEmail] = useState("");
  const [name, setName] = useState("");
  const [password, setPassword] = useState("");
  const [confirmPassword, setConfirmPassword] = useState("");
  const [error, setError] = useState<string | null>(null);

  const getPasswordStrength = (pass: string) => {
    let score = 0;
    if (pass.length >= 8) score++;
    if (/[A-Z]/.test(pass)) score++;
    if (/[0-9]/.test(pass)) score++;
    if (/[^A-Za-z0-9]/.test(pass)) score++;
    return score;
  };

  const strength = getPasswordStrength(password);
  const [isLoading, setIsLoading] = useState(false);
  const [seedPhrase, setSeedPhrase] = useState<string | null>(null);

  const handleSubmit = async (e: React.FormEvent) => {
    e.preventDefault();
    if (password !== confirmPassword) {
      setError("Passwords do not match");
      return;
    }

    if (
      // Backend `validate_registration` (src/auth2/mod.rs) rejects anything under 12
      // chars — keep this in sync so users don't pass client validation only to hit a
      // confusing 400 from the server.
      password.length < 12 ||
      !/[A-Z]/.test(password) ||
      !/[0-9]/.test(password)
    ) {
      setError("Password must be 12+ chars, with 1 uppercase & 1 number");
      return;
    }

    setIsLoading(true);
    setError(null);
    try {
      const response = await authClient.register(email, name, password);
      setSeedPhrase(response.seed_phrase);
    } catch (err) {
      setError(err instanceof Error ? err.message : "Registration failed");
    } finally {
      setIsLoading(false);
    }
  };

  if (seedPhrase) {
    return (
      <div className="w-full h-screen bg-[#050505] flex items-center justify-center text-white font-mono relative overflow-hidden">
        <ParticleBackground />
        <motion.div
          initial={{ opacity: 0, scale: 0.95 }}
          animate={{ opacity: 1, scale: 1 }}
          className="z-10 bg-black/60 backdrop-blur-md p-8 rounded-2xl border border-[#39ff14]/30 max-w-md w-full"
        >
          <h1 className="text-xl mb-4 font-bold tracking-widest text-[#39ff14] uppercase">
            Emergency Recovery Seed
          </h1>
          <p className="text-xs opacity-70 mb-6 leading-relaxed">
            Write down these 24 words and keep them safe. This is the{" "}
            <span className="text-[#39ff14]">ONLY WAY</span> to recover your
            account if you lose access.
          </p>

          <SeedPhraseDisplay phrase={seedPhrase} />

          <button
            type="button"
            className="w-full bg-[#39ff14] text-black font-bold text-sm tracking-widest py-3 rounded-lg hover:shadow-[0_0_15px_rgba(57,255,20,0.5)] transition-all mt-8"
            onClick={() => (window.location.hash = "#/2fa/setup")}
          >
            I HAVE SAVED MY WORDS
          </button>
        </motion.div>
      </div>
    );
  }

  return (
    <div className="w-full h-screen bg-[#050505] flex items-center justify-center text-white font-mono relative overflow-hidden">
      <ParticleBackground />
      <motion.div
        initial={{ opacity: 0, y: 20 }}
        animate={{ opacity: 1, y: 0 }}
        className="z-10 bg-black/60 backdrop-blur-md p-8 rounded-2xl border border-white/10 max-w-md w-full"
      >
        <h1 className="text-xl mb-2 font-bold tracking-widest text-[#39ff14]">
          REGISTER OPERATOR
        </h1>
        <p className="text-xs opacity-60 mb-8 leading-relaxed uppercase tracking-tighter">
          Join the local code graph collective
        </p>

        <form onSubmit={handleSubmit} className="flex flex-col gap-4">
          <div className="flex flex-col gap-1 w-full">
            <label
              htmlFor="register-name-input"
              className="text-xs text-white/60 uppercase tracking-widest"
            >
              Name
            </label>
            <input
              id="register-name-input"
              className="w-full bg-white/5 border border-white/10 rounded-lg p-3 text-sm focus:border-[#39ff14] focus:outline-none transition-colors font-mono"
              value={name}
              onChange={(e) => setName(e.target.value)}
              placeholder="Case-01"
              required
              aria-invalid={Boolean(error)}
              aria-describedby={error ? "register-form-error" : undefined}
            />
          </div>

          <div className="flex flex-col gap-1 w-full">
            <label
              htmlFor="register-email-input"
              className="text-xs text-white/60 uppercase tracking-widest"
            >
              Email
            </label>
            <input
              id="register-email-input"
              className="w-full bg-white/5 border border-white/10 rounded-lg p-3 text-sm focus:border-[#39ff14] focus:outline-none transition-colors font-mono"
              value={email}
              onChange={(e) => setEmail(e.target.value)}
              placeholder="operator@xavier.local"
              type="email"
              required
              aria-invalid={Boolean(error)}
              aria-describedby={error ? "register-form-error" : undefined}
            />
          </div>

          <div className="flex flex-col gap-2">
            <PasswordInput
              id="register-password-input"
              label="Password"
              value={password}
              onChange={(e) => setPassword(e.target.value)}
              required
              aria-invalid={Boolean(error)}
              aria-describedby={error ? "register-form-error" : undefined}
            />
            {password && (
              <div className="flex gap-1 h-1">
                {[1, 2, 3, 4].map((step) => (
                  <div
                    key={step}
                    className={`flex-1 rounded-full transition-colors ${
                      strength >= step
                        ? step <= 2
                          ? "bg-red-500"
                          : step === 3
                            ? "bg-yellow-500"
                            : "bg-[#39ff14]"
                        : "bg-white/10"
                    }`}
                  />
                ))}
              </div>
            )}
          </div>

          <PasswordInput
            id="register-confirm-password-input"
            label="Confirm Password"
            value={confirmPassword}
            onChange={(e) => setConfirmPassword(e.target.value)}
            required
            aria-invalid={Boolean(error)}
            aria-describedby={error ? "register-form-error" : undefined}
          />

          <FormError id="register-form-error" message={error} />

          <button
            type="submit"
            disabled={isLoading}
            className="w-full bg-[#39ff14] text-black font-bold text-sm tracking-widest py-3 rounded-lg hover:shadow-[0_0_15px_rgba(57,255,20,0.5)] transition-all mt-4 disabled:opacity-50"
          >
            {isLoading ? "PROVISIONING..." : "REGISTER ACCOUNT"}
          </button>
        </form>

        <div className="mt-8">
          <button
            type="button"
            onClick={() => (window.location.hash = "#/login")}
            className="text-[10px] text-white/40 hover:text-[#39ff14] transition-colors uppercase tracking-widest"
          >
            Back to login
          </button>
        </div>
      </motion.div>
    </div>
  );
};
