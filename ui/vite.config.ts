import { defineConfig, type Plugin } from "vite";
import { viteSingleFile } from "vite-plugin-singlefile";

function releaseDevDebugExclusionPlugin(): Plugin {
  return {
    name: "agy-release-dev-debug-exclusion",
    enforce: "pre",
    async resolveId(source, importer, options) {
      const resolved = await this.resolve(source, importer, {
        ...options,
        skipSelf: true,
      });
      if (!resolved) return null;
      const norm = resolved.id.replaceAll("\\", "/");
      if (norm.endsWith("/ui/src/dev_debug/bridge.ts")) {
        return `${resolved.id.slice(0, -"bridge.ts".length)}bridge.release.ts`;
      }
      if (norm.endsWith("/ui/src/dev_debug/style_entry.ts")) {
        return `${resolved.id.slice(0, -"style_entry.ts".length)}style_entry.release.ts`;
      }
      return null;
    },
  };
}

export default defineConfig(({ mode }) => {
  const devDebug = mode === "dev-debug";
  return {
    define: {
      __AGY_DEV_DEBUG__: JSON.stringify(devDebug),
    },
    plugins: [
      ...(devDebug ? [] : [releaseDevDebugExclusionPlugin()]),
      viteSingleFile({ removeViteModuleLoader: true }),
    ],
    build: {
      outDir: devDebug ? "dist-dev" : "dist",
      target: "es2022",
      sourcemap: false,
      modulePreload: false,
    },
  };
});
