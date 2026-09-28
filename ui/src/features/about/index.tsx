import { Badge, Panel } from "../../design";
import { DBIP_ATTRIBUTION_TEXT, DBIP_ATTRIBUTION_URL } from "./attribution";
import { DOCUMENTATION_URL, LICENSE_URL, SOURCE_CODE_URL, THIRD_PARTY_NOTICES_URL } from "./links";
import { useAppInfo } from "./useAppInfo";
import "./about.css";

const LICENCE_NAME = "MIT";

/** Never renders a fabricated `0`/blank value for app info that hasn't loaded yet or failed. */
function factValue(value: string | null, loading: boolean): string {
  if (loading) return "Loading...";
  return value ?? "Unavailable";
}

/**
 * About screen (item 2-14 step 4, end-user links per 20-17): app
 * name/version, licence, source code/documentation/third-party notices
 * links, and the DB-IP Lite CC BY 4.0 attribution the app currently has
 * nowhere else. Reachable from the sidebar's "About" entry
 * (`ui/src/app/shell/Sidebar.tsx`) and `/about`
 * (`ui/src/app/routes.tsx`).
 */
export default function AboutPage() {
  const { name, version, loading, error } = useAppInfo();

  return (
    <section className="au-about">
      <h1 className="au-about__title">About</h1>

      <Panel title="Application">
        <dl className="au-about__facts">
          <div className="au-about__fact">
            <dt>Name</dt>
            <dd>{factValue(name, loading)}</dd>
          </div>
          <div className="au-about__fact">
            <dt>Version</dt>
            <dd>{factValue(version, loading)}</dd>
          </div>
          <div className="au-about__fact">
            <dt>Licence</dt>
            <dd>
              <a href={LICENSE_URL} target="_blank" rel="noreferrer noopener">
                {LICENCE_NAME}
              </a>
            </dd>
          </div>
        </dl>
        {error && <Badge tone="danger">Could not read app name/version from Tauri: {error}</Badge>}
      </Panel>

      <Panel title="Links">
        <ul className="au-about__links">
          <li>
            <a href={SOURCE_CODE_URL} target="_blank" rel="noreferrer noopener">
              Source code
            </a>
          </li>
          <li>
            <a href={DOCUMENTATION_URL} target="_blank" rel="noreferrer noopener">
              Documentation
            </a>
          </li>
          <li>
            <a href={THIRD_PARTY_NOTICES_URL} target="_blank" rel="noreferrer noopener">
              Third-party notices
            </a>
          </li>
        </ul>
      </Panel>

      <Panel title="DB-IP Lite attribution">
        <p>
          IP geolocation data is provided by DB-IP Lite under a Creative Commons Attribution 4.0
          International licence, which requires this notice to remain visible in the app:
        </p>
        <p className="au-about__attribution">
          <a href={DBIP_ATTRIBUTION_URL} target="_blank" rel="noreferrer">
            {DBIP_ATTRIBUTION_TEXT}
          </a>
        </p>
      </Panel>
    </section>
  );
}
