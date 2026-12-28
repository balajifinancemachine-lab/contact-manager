package main

import (
	"archive/zip"
	"bufio"
	"bytes"
	"embed"
	"encoding/csv"
	"encoding/json"
	"flag"
	"fmt"
	"io"
	"io/fs"
	"net"
	"net/http"
	"os"
	"os/exec"
	"path/filepath"
	"sort"
	"strings"
	"syscall"
	"time"
	"unicode"
)

//go:embed web/*
var webFS embed.FS

//go:embed source.zip
var sourceZipBytes []byte

const (
	appTitle    = "Contact Manager Pro"
	defaultPort = 18103
)

var appDir string

func detectAppDir() string {
	if exe, err := os.Executable(); err == nil {
		return filepath.Dir(exe)
	}
	wd, _ := os.Getwd()
	return wd
}

func extractSource(dest string) error {
	if dest == "" {
		dest = filepath.Join(appDir, "extracted_source")
	}
	if err := os.MkdirAll(dest, 0o755); err != nil {
		return err
	}
	r, err := zip.NewReader(bytes.NewReader(sourceZipBytes), int64(len(sourceZipBytes)))
	if err != nil {
		return err
	}
	for _, f := range r.File {
		target := filepath.Join(dest, filepath.FromSlash(f.Name))
		if !strings.HasPrefix(filepath.Clean(target), filepath.Clean(dest)+string(os.PathSeparator)) && filepath.Clean(target) != filepath.Clean(dest) {
			continue
		}
		if f.FileInfo().IsDir() {
			_ = os.MkdirAll(target, 0o755)
			continue
		}
		_ = os.MkdirAll(filepath.Dir(target), 0o755)
		rc, err := f.Open()
		if err != nil {
			return err
		}
		out, err := os.Create(target)
		if err != nil {
			_ = rc.Close()
			return err
		}
		_, err = io.Copy(out, rc)
		_ = rc.Close()
		_ = out.Close()
		if err != nil {
			return err
		}
	}
	return nil
}

func findAppBrowser() string {
	for _, c := range []string{
		`C:\Program Files\Google\Chrome\Application\chrome.exe`,
		`C:\Program Files (x86)\Google\Chrome\Application\chrome.exe`,
		`C:\Program Files\Chromium\Application\chrome.exe`,
		`C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe`,
		`C:\Program Files\Microsoft\Edge\Application\msedge.exe`,
	} {
		if _, err := os.Stat(c); err == nil {
			return c
		}
	}
	return ""
}

func openAppContainer(url string) {
	if b := findAppBrowser(); b != "" {
		cmd := exec.Command(b, "--app="+url, "--window-size=1280,820")
		cmd.SysProcAttr = &syscall.SysProcAttr{CreationFlags: 0x08000000}
		_ = cmd.Start()
		return
	}
	cmd := exec.Command("rundll32", "url.dll,FileProtocolHandler", url)
	cmd.SysProcAttr = &syscall.SysProcAttr{CreationFlags: 0x08000000}
	_ = cmd.Start()
}

func pickPort(preferred int) (net.Listener, int, error) {
	if ln, err := net.Listen("tcp", fmt.Sprintf("127.0.0.1:%d", preferred)); err == nil {
		return ln, preferred, nil
	}
	ln, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		return nil, 0, err
	}
	return ln, ln.Addr().(*net.TCPAddr).Port, nil
}

func writeJSON(w http.ResponseWriter, code int, v any) {
	w.Header().Set("Content-Type", "application/json; charset=utf-8")
	w.WriteHeader(code)
	_ = json.NewEncoder(w).Encode(v)
}

type Contact struct {
	Name  string `json:"name"`
	Phone string `json:"phone"`
	Email string `json:"email,omitempty"`
}

func normPhone(raw string) string {
	var b strings.Builder
	for _, r := range raw {
		if unicode.IsDigit(r) {
			b.WriteRune(r)
		}
	}
	d := b.String()
	if len(d) == 10 {
		return "+91" + d
	}
	if len(d) == 11 && strings.HasPrefix(d, "0") {
		return "+91" + d[1:]
	}
	if len(d) == 12 && strings.HasPrefix(d, "91") {
		return "+" + d
	}
	if len(d) >= 8 {
		return "+" + d
	}
	return ""
}

func parseVCF(r io.Reader) []Contact {
	var out []Contact
	sc := bufio.NewScanner(r)
	sc.Buffer(make([]byte, 0, 64*1024), 4<<20)
	var curName, curEmail string
	var curPhones []string
	flush := func() {
		for _, p := range curPhones {
			if np := normPhone(p); np != "" {
				n := strings.TrimSpace(curName)
				if n == "" {
					n = np
				}
				out = append(out, Contact{Name: n, Phone: np, Email: strings.TrimSpace(curEmail)})
			}
		}
		curName, curEmail, curPhones = "", "", nil
	}
	for sc.Scan() {
		line := strings.TrimSpace(sc.Text())
		up := strings.ToUpper(line)
		switch {
		case up == "BEGIN:VCARD":
			curName, curEmail, curPhones = "", "", nil
		case up == "END:VCARD":
			flush()
		case strings.HasPrefix(up, "FN:"):
			curName = strings.TrimSpace(line[3:])
		case strings.HasPrefix(up, "FN;"):
			if idx := strings.IndexByte(line, ':'); idx >= 0 {
				curName = strings.TrimSpace(line[idx+1:])
			}
		case strings.HasPrefix(up, "TEL"):
			if idx := strings.IndexByte(line, ':'); idx >= 0 {
				curPhones = append(curPhones, line[idx+1:])
			}
		case strings.HasPrefix(up, "EMAIL"):
			if idx := strings.IndexByte(line, ':'); idx >= 0 {
				curEmail = line[idx+1:]
			}
		}
	}
	return out
}

func parseCSVContacts(r io.Reader) []Contact {
	cr := csv.NewReader(r)
	cr.FieldsPerRecord = -1
	rows, err := cr.ReadAll()
	if err != nil || len(rows) == 0 {
		return nil
	}
	var out []Contact
	nameCol, phoneCol, emailCol := -1, -1, -1
	for i, h := range rows[0] {
		hl := strings.ToLower(strings.TrimSpace(h))
		if nameCol < 0 && (strings.Contains(hl, "name") || strings.Contains(hl, "first")) {
			nameCol = i
		}
		if phoneCol < 0 && (strings.Contains(hl, "phone") || strings.Contains(hl, "mobile") || strings.Contains(hl, "tel")) {
			phoneCol = i
		}
		if emailCol < 0 && strings.Contains(hl, "email") {
			emailCol = i
		}
	}
	start := 1
	if phoneCol < 0 {
		start = 0
		nameCol, phoneCol = 0, 1
	}
	for _, row := range rows[start:] {
		if phoneCol >= len(row) {
			continue
		}
		np := normPhone(row[phoneCol])
		if np == "" {
			continue
		}
		n := np
		if nameCol >= 0 && nameCol < len(row) && strings.TrimSpace(row[nameCol]) != "" {
			n = strings.TrimSpace(row[nameCol])
		}
		em := ""
		if emailCol >= 0 && emailCol < len(row) {
			em = strings.TrimSpace(row[emailCol])
		}
		out = append(out, Contact{Name: n, Phone: np, Email: em})
	}
	return out
}

func dedupe(in []Contact) ([]Contact, int) {
	seen := make(map[string]Contact)
	dups := 0
	for _, c := range in {
		if cur, ok := seen[c.Phone]; ok {
			dups++
			if len(c.Name) > len(cur.Name) && !strings.HasPrefix(c.Name, "+") {
				cur.Name = c.Name
			}
			if cur.Email == "" && c.Email != "" {
				cur.Email = c.Email
			}
			seen[c.Phone] = cur
		} else {
			seen[c.Phone] = c
		}
	}
	out := make([]Contact, 0, len(seen))
	for _, c := range seen {
		out = append(out, c)
	}
	sort.Slice(out, func(i, j int) bool { return strings.ToLower(out[i].Name) < strings.ToLower(out[j].Name) })
	return out, dups
}

func main() {
	appDir = detectAppDir()
	extractFlag := flag.String("extract-source", "", "Extract embedded source codebase and exit")
	extractDefault := flag.Bool("extract", false, "Extract embedded source codebase to ./extracted_source and exit")
	portFlag := flag.Int("port", defaultPort, "Localhost HTTP port")
	noBrowser := flag.Bool("no-browser", false, "Start server without opening container window")
	flag.Parse()

	if *extractDefault || *extractFlag != "" {
		if err := extractSource(*extractFlag); err != nil {
			os.Exit(1)
		}
		os.Exit(0)
	}

	ln, port, err := pickPort(*portFlag)
	if err != nil {
		os.Exit(1)
	}
	url := fmt.Sprintf("http://127.0.0.1:%d", port)

	mux := http.NewServeMux()
	sub, _ := fs.Sub(webFS, "web")
	mux.Handle("/", http.FileServer(http.FS(sub)))

	mux.HandleFunc("/api/info", func(w http.ResponseWriter, r *http.Request) {
		writeJSON(w, 200, map[string]any{"app": appTitle, "source_size_kb": len(sourceZipBytes) / 1024})
	})

	mux.HandleFunc("/api/dedupe", func(w http.ResponseWriter, r *http.Request) {
		if err := r.ParseMultipartForm(32 << 20); err != nil {
			writeJSON(w, 400, map[string]any{"ok": false, "error": err.Error()})
			return
		}
		var all []Contact
		for _, fh := range r.MultipartForm.File["files"] {
			f, err := fh.Open()
			if err != nil {
				continue
			}
			ext := strings.ToLower(filepath.Ext(fh.Filename))
			if ext == ".vcf" {
				all = append(all, parseVCF(f)...)
			} else {
				all = append(all, parseCSVContacts(f)...)
			}
			_ = f.Close()
		}
		unique, dups := dedupe(all)
		writeJSON(w, 200, map[string]any{"ok": true, "total": len(all), "unique": len(unique), "duplicates": dups, "contacts": unique})
	})

	mux.HandleFunc("/api/source.zip", func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Content-Type", "application/zip")
		w.Header().Set("Content-Disposition", `attachment; filename="ContactManager_source.zip"`)
		_, _ = w.Write(sourceZipBytes)
	})
	mux.HandleFunc("/api/extract-source", func(w http.ResponseWriter, r *http.Request) {
		dest := filepath.Join(appDir, "extracted_source")
		if err := extractSource(dest); err != nil {
			writeJSON(w, 500, map[string]any{"ok": false, "error": err.Error()})
			return
		}
		writeJSON(w, 200, map[string]any{"ok": true, "path": dest})
	})
	mux.HandleFunc("/api/shutdown", func(w http.ResponseWriter, r *http.Request) {
		writeJSON(w, 200, map[string]any{"ok": true})
		go func() { time.Sleep(150 * time.Millisecond); os.Exit(0) }()
	})

	if !*noBrowser {
		go func() { time.Sleep(250 * time.Millisecond); openAppContainer(url) }()
	}
	_ = http.Serve(ln, mux)
}
