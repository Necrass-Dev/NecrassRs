import React from 'react';
import { createRoot } from 'react-dom/client';
import { GraphiQL } from 'graphiql';
import { createGraphiQLFetcher } from '@graphiql/toolkit';
import 'graphiql/style.css';
import editorWorker from 'necrassrs-worker:monaco-editor/esm/vs/editor/editor.worker.js';
import jsonWorker from 'necrassrs-worker:monaco-editor/esm/vs/language/json/json.worker.js';
import graphqlWorker from 'necrassrs-worker:monaco-graphql/esm/graphql.worker.js';

// Workers start from Blob URLs built from bundled sources, so the page never
// fetches executable code from another origin.
function startWorker(source, label) {
  const url = URL.createObjectURL(new Blob([source], { type: 'text/javascript' }));
  try {
    return new Worker(url, { name: label });
  } finally {
    URL.revokeObjectURL(url);
  }
}

globalThis.MonacoEnvironment = {
  getWorker(_workerId, label) {
    switch (label) {
      case 'json':
        return startWorker(jsonWorker, label);
      case 'graphql':
        return startWorker(graphqlWorker, label);
    }
    return startWorker(editorWorker, label);
  },
};

const element = document.getElementById('graphiql');
const fetcher = createGraphiQLFetcher({ url: element.dataset.endpoint });
createRoot(element).render(React.createElement(GraphiQL, { fetcher }));
