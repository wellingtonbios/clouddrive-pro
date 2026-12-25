/** @type {import('tailwindcss').Config} */
export default {
  content: ["./index.html", "./src/**/*.{ts,tsx}"],
  darkMode: "class",
  theme: {
    extend: {
      colors: {
        brand: {
          50: "#eef6ff",
          100: "#d9eaff",
          500: "#2b7fff",
          600: "#1f66e0",
          700: "#1a54b8",
          900: "#0e2c5e",
        },
      },
    },
  },
  plugins: [],
};
