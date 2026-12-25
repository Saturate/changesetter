import { DocsLayout } from 'fumadocs-ui/layouts/docs';
import { Provider } from '@/components/provider';
import { source } from '@/lib/source';
import 'fumadocs-ui/style.css';
import './global.css';
import type { Metadata } from 'next';
import type { ReactNode } from 'react';

export const metadata: Metadata = {
  metadataBase: new URL('https://changesetter.akj.io'),
  title: {
    template: '%s | changesetter',
    default: 'changesetter',
  },
  description: 'Polyglot changeset management CLI',
};

export default function Layout({ children }: { children: ReactNode }) {
  return (
    <html lang="en" suppressHydrationWarning>
      <body>
        <Provider>
          <DocsLayout
            tree={source.pageTree}
            nav={{ title: 'changesetter' }}
            githubUrl="https://github.com/Saturate/changesetter"
          >
            {children}
          </DocsLayout>
        </Provider>
      </body>
    </html>
  );
}
