// What the site shows from GitHub, read when it builds so the numbers and links
// are real ones: the repo's star count and the newest release's downloads. The
// unauthenticated API allows 60 requests an hour; CI passes its token instead.
// A failed request falls back to plain links to GitHub.

const REPO = "donnes/monodrive";
export const REPO_URL = `https://github.com/${REPO}`;
export const RELEASES_URL = `${REPO_URL}/releases`;

const api = <T>(path: string): Promise<T | null> =>
  fetch(`https://api.github.com/repos/${REPO}${path}`, {
    headers: {
      Accept: "application/vnd.github+json",
      ...(import.meta.env.GITHUB_TOKEN && { Authorization: `Bearer ${import.meta.env.GITHUB_TOKEN}` }),
    },
  })
    .then((res) => (res.ok ? (res.json() as Promise<T>) : null))
    .catch(() => null);

let stars: Promise<number | null> | undefined;

export const githubStars = () =>
  (stars ??= api<{ stargazers_count?: unknown }>("").then((repo) =>
    typeof repo?.stargazers_count === "number" ? repo.stargazers_count : null,
  ));

/** 4, 980, 1.2k, 24k. */
export const formatStars = (n: number) =>
  n < 1000 ? String(n) : `${(n / 1000).toFixed(n < 10_000 ? 1 : 0).replace(/\.0$/, "")}k`;

/** What a release offers: the Mac disk image, the Linux tarball and the Debian package. */
export type Platform = "macos" | "linux" | "deb";

export interface Download {
  name: string;
  url: string;
  size: number;
  checksum?: string;
}

export interface Release {
  version: string;
  url: string;
  downloads: Partial<Record<Platform, Download>>;
}

interface ApiRelease {
  tag_name: string;
  html_url: string;
  draft: boolean;
  prerelease: boolean;
  assets: { name: string; browser_download_url: string; size: number }[];
}

// The names scripts/release and scripts/release-linux give their files.
const FILES: Record<Platform, RegExp> = {
  macos: /^Monodrive-.+-arm64\.dmg$/,
  linux: /^Monodrive-.+-x86_64-linux\.tar\.gz$/,
  deb: /^Monodrive-.+-amd64\.deb$/,
};

let release: Promise<Release | null> | undefined;

/** The newest stable release with downloads, or the newest nightly before there is one. */
export const latestRelease = () =>
  (release ??= api<ApiRelease[]>("/releases?per_page=30").then((all) => {
    const published = (all ?? []).filter((r) => !r.draft && r.assets.some((a) => FILES.macos.test(a.name)));
    const pick = published.find((r) => !r.prerelease) ?? published[0];
    if (!pick) return null;
    const downloads: Release["downloads"] = {};
    for (const platform of Object.keys(FILES) as Platform[]) {
      const file = pick.assets.find((a) => FILES[platform].test(a.name));
      if (!file) continue;
      const sum = pick.assets.find((a) => a.name === `${file.name}.sha256`);
      downloads[platform] = {
        name: file.name,
        url: file.browser_download_url,
        size: file.size,
        checksum: sum?.browser_download_url,
      };
    }
    return { version: pick.tag_name.replace(/^v/, ""), url: pick.html_url, downloads };
  }));

/** 21 MB. */
export const formatSize = (bytes: number) => `${Math.round(bytes / 1_000_000)} MB`;
