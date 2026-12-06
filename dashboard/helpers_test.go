package main

import (
	"context"
	"encoding/json"
	"io"
	"net/http/httptest"
	"testing"
)

// serve sends one request through the full router and returns the recorder.
func serve(server *DashboardServer, method, path string, body io.Reader) *httptest.ResponseRecorder {
	rec := httptest.NewRecorder()
	server.routes().ServeHTTP(rec, httptest.NewRequest(method, path, body))
	return rec
}

func decodeJSON(t *testing.T, rec *httptest.ResponseRecorder) map[string]any {
	t.Helper()
	var out map[string]any
	if err := json.Unmarshal(rec.Body.Bytes(), &out); err != nil {
		t.Fatalf("response is not JSON (code %d): %q", rec.Code, rec.Body.String())
	}
	return out
}

// fakeEngine stands in for the Rust binary: it records the last call and returns a fixed response.
type fakeEngine struct {
	calls    int
	lastTool string
	lastArgs map[string]any
	response string
	err      error
}

func installFakeEngine(server *DashboardServer, response string) *fakeEngine {
	engine := &fakeEngine{response: response}
	server.engineCall = func(_ context.Context, toolName string, arguments any) ([]byte, error) {
		engine.calls++
		engine.lastTool = toolName
		raw, _ := json.Marshal(arguments)
		engine.lastArgs = nil
		_ = json.Unmarshal(raw, &engine.lastArgs)
		if engine.err != nil {
			return nil, engine.err
		}
		return []byte(engine.response), nil
	}
	return engine
}
