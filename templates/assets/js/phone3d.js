import * as THREE from "three";
import { RoomEnvironment } from "three/addons/environments/RoomEnvironment.js";

export const PW = 3.6;
export const PL = 7.5;
export const PR = 0.62;
export const Y0 = [0, 0.07, 0, 0.38, 0.44];
export const ORDER = [4, 3, 2, 1, 0];

export const clamp = (x, a, b) => Math.min(b, Math.max(a, x));
export const smooth = (a, b, x) => {
  const t = clamp((x - a) / (b - a), 0, 1);
  return t * t * (3 - 2 * t);
};
export const inOut3 = (x) => (x < 0.5 ? 4 * x * x * x : 1 - Math.pow(-2 * x + 2, 3) / 2);
export const out3 = (x) => 1 - Math.pow(1 - x, 3);
export const hash = (n) => {
  const s = Math.sin(n * 127.1 + 311.7) * 43758.5453;
  return s - Math.floor(s);
};

export function makeTex(cw, ch, draw) {
  const c = document.createElement("canvas");
  c.width = cw;
  c.height = ch;
  draw(c.getContext("2d"), cw, ch);
  const t = new THREE.CanvasTexture(c);
  t.colorSpace = THREE.SRGBColorSpace;
  t.anisotropy = 8;
  return t;
}

function rrShape(w, l, r, hole) {
  const s = new THREE.Shape();
  const x = -w / 2;
  const y = -l / 2;
  s.moveTo(x + r, y);
  s.lineTo(x + w - r, y);
  s.absarc(x + w - r, y + r, r, -Math.PI / 2, 0);
  s.lineTo(x + w, y + l - r);
  s.absarc(x + w - r, y + l - r, r, 0, Math.PI / 2);
  s.lineTo(x + r, y + l);
  s.absarc(x + r, y + l - r, r, Math.PI / 2, Math.PI);
  s.lineTo(x, y + r);
  s.absarc(x + r, y + r, r, Math.PI, Math.PI * 1.5);
  if (hole) s.holes.push(hole);
  return s;
}

function rrPath(w, l, r) {
  const p = new THREE.Path();
  const x = -w / 2;
  const y = -l / 2;
  p.moveTo(x + r, y);
  p.lineTo(x + w - r, y);
  p.absarc(x + w - r, y + r, r, -Math.PI / 2, 0);
  p.lineTo(x + w, y + l - r);
  p.absarc(x + w - r, y + l - r, r, 0, Math.PI / 2);
  p.lineTo(x + r, y + l);
  p.absarc(x + r, y + l - r, r, Math.PI / 2, Math.PI);
  p.lineTo(x, y + r);
  p.absarc(x + r, y + r, r, Math.PI, Math.PI * 1.5);
  return p;
}

function slab(w, l, r, t, mat, bevel = 0.025, hole) {
  const g = new THREE.ExtrudeGeometry(rrShape(w, l, r, hole), {
    depth: t,
    bevelEnabled: bevel > 0,
    bevelSize: bevel,
    bevelThickness: bevel * 0.8,
    bevelSegments: 4,
    curveSegments: 24,
  });
  g.rotateX(-Math.PI / 2);
  return new THREE.Mesh(g, mat);
}

function faceUV(mesh, w, l) {
  const g = mesh.geometry;
  const p = g.attributes.position;
  const uv = new Float32Array(p.count * 2);
  for (let i = 0; i < p.count; i++) {
    uv[i * 2] = p.getX(i) / w + 0.5;
    uv[i * 2 + 1] = -p.getZ(i) / l + 0.5;
  }
  g.setAttribute("uv", new THREE.BufferAttribute(uv, 2));
}

export function createPhoneStage(canvas, W, H, options = {}) {
  const renderer = new THREE.WebGLRenderer({ canvas, antialias: true, alpha: true });
  renderer.setSize(W, H, false);
  renderer.setPixelRatio(1);
  renderer.setClearColor(0x000000, 0);
  renderer.toneMapping = THREE.ACESFilmicToneMapping;
  renderer.toneMappingExposure = 1.04;

  const scene = new THREE.Scene();
  const pm = new THREE.PMREMGenerator(renderer);
  scene.environment = pm.fromScene(new RoomEnvironment(), 0.04).texture;
  scene.environmentIntensity = 0.58;

  const key = new THREE.DirectionalLight(0xffffff, 2.0);
  key.position.set(-6, 12, 8);
  scene.add(key);

  const rim = new THREE.DirectionalLight(0x66e0ff, 1.3);
  rim.position.set(8, 4, -7);
  scene.add(rim);

  const warmRim = new THREE.DirectionalLight(0xff8c5a, 0.85);
  warmRim.position.set(-7, -3, -5);
  scene.add(warmRim);

  scene.add(new THREE.HemisphereLight(0xcfe0ff, 0x101318, 0.42));

  const camera = new THREE.PerspectiveCamera(26, W / H, 0.5, 200);
  const phone = new THREE.Group();
  scene.add(phone);
  const parts = [];

  function part(y1) {
    const g = new THREE.Group();
    g.userData.y1 = y1;
    phone.add(g);
    parts.push(g);
    return g;
  }

  // 0: Back glass + MagSafe coil
  const back = part(0);
  {
    const m = new THREE.MeshPhysicalMaterial({
      color: 0x2c3340,
      roughness: 0.48,
      metalness: 0.2,
      clearcoat: 0.45,
      clearcoatRoughness: 0.45,
    });
    back.add(slab(PW, PL, PR, 0.07, m));
    const ringM = new THREE.MeshStandardMaterial({ color: 0xc4c8ce, metalness: 1, roughness: 0.38 });
    const mag = new THREE.Mesh(new THREE.TorusGeometry(1.05, 0.07, 16, 96), ringM);
    mag.rotation.x = Math.PI / 2;
    mag.scale.z = 0.5;
    mag.position.set(0, 0.11, 0.35);
    back.add(mag);
    const coil = new THREE.Mesh(
      new THREE.CylinderGeometry(0.78, 0.78, 0.05, 64),
      new THREE.MeshStandardMaterial({ color: 0xb87f4e, metalness: 0.9, roughness: 0.42 })
    );
    coil.position.set(0, 0.1, 0.35);
    back.add(coil);
    const coilC = new THREE.Mesh(
      new THREE.CylinderGeometry(0.3, 0.3, 0.06, 48),
      new THREE.MeshStandardMaterial({ color: 0x23262b, roughness: 0.6 })
    );
    coilC.position.set(0, 0.105, 0.35);
    back.add(coilC);
  }

  // 1: Battery + Logic board + Camera optics
  const inner = part(options.innerY ?? 1.65);
  let batMat, pcbMat;
  {
    const batT = makeTex(520, 760, (x, w, h) => {
      const g = x.createLinearGradient(0, 0, w, h);
      g.addColorStop(0, "#292d35");
      g.addColorStop(1, "#171a1f");
      x.fillStyle = g;
      x.fillRect(0, 0, w, h);
      x.strokeStyle = "rgba(255,255,255,0.12)";
      x.lineWidth = 3;
      x.strokeRect(24, 24, w - 48, h - 48);
      x.fillStyle = "#e6e3dd";
      x.font = "700 44px Inter";
      x.fillText("Li-ion CELL", 54, 120);
      x.fillStyle = "#9ba3b0";
      x.font = "600 30px Inter";
      x.fillText("3,582 mAh · 3.88 V", 54, 174);
      x.fillStyle = "#00d4ff";
      x.fillRect(54, h - 110, 120, 10);
    });
    batMat = new THREE.MeshStandardMaterial({
      color: 0xffffff,
      map: batT,
      emissive: 0x00d4ff,
      emissiveIntensity: 0,
      roughness: 0.55,
      metalness: 0.25,
    });
    const bat = slab(2.7, 3.95, 0.28, 0.16, batMat, 0.02);
    faceUV(bat, 2.7, 3.95);
    bat.position.set(0.18, 0, 1.25);
    inner.add(bat);

    const pcbT = makeTex(600, 480, (x, w, h) => {
      x.fillStyle = "#0d2b22";
      x.fillRect(0, 0, w, h);
      x.strokeStyle = "rgba(222,182,98,0.65)";
      x.lineWidth = 2;
      for (let i = 0; i < 26; i++) {
        const y = 20 + i * 17;
        x.beginPath();
        x.moveTo(10, y);
        x.lineTo(150 + ((i * 37) % 200), y);
        x.lineTo(180 + ((i * 37) % 200), y + 14);
        x.lineTo(w - 20, y + 14);
        x.stroke();
      }
      x.fillStyle = "rgba(222,182,98,0.85)";
      for (let i = 0; i < 40; i++) x.fillRect(30 + ((i * 53) % 540), 30 + ((i * 97) % 420), 8, 8);
    });
    pcbMat = new THREE.MeshStandardMaterial({
      color: 0xffffff,
      map: pcbT,
      emissive: 0x00d4ff,
      emissiveIntensity: 0,
      roughness: 0.58,
      metalness: 0.35,
    });
    const pcb = slab(3.05, 2.55, 0.3, 0.06, pcbMat, 0.015);
    faceUV(pcb, 3.05, 2.55);
    pcb.position.set(0.05, 0, -2.25);
    inner.add(pcb);

    const shield = new THREE.MeshStandardMaterial({ color: 0xb8bcc2, metalness: 1, roughness: 0.38 });
    const chipM = new THREE.MeshStandardMaterial({ color: 0x16181b, metalness: 0.4, roughness: 0.42 });
    const box = (w, h, d, m, x, y, z) => {
      const b = new THREE.Mesh(new THREE.BoxGeometry(w, h, d), m);
      b.position.set(x, y, z);
      inner.add(b);
    };
    box(1.05, 0.08, 0.95, shield, 0.55, 0.11, -2.35);
    box(0.62, 0.05, 0.62, chipM, 0.55, 0.165, -2.35);
    box(0.55, 0.07, 0.4, shield, -0.6, 0.1, -1.55);
    box(0.38, 0.06, 0.5, chipM, 0.0, 0.1, -3.0);
    box(0.7, 0.06, 0.3, shield, 0.6, 0.1, -1.35);
    [[-1.0, -2.25], [-1.0, -1.95], [-1.3, -1.95]].forEach(([x, z]) => {
      const cam = new THREE.Mesh(
        new THREE.CylinderGeometry(0.25, 0.25, 0.18, 40),
        new THREE.MeshStandardMaterial({ color: 0x6d7178, metalness: 0.9, roughness: 0.38 })
      );
      cam.position.set(x - 0.1, 0.13, z - 0.6);
      inner.add(cam);
      const lens = new THREE.Mesh(
        new THREE.CylinderGeometry(0.17, 0.17, 0.02, 40),
        new THREE.MeshPhysicalMaterial({ color: 0x05070a, roughness: 0.1, clearcoat: 1, iridescence: 0.7 })
      );
      lens.position.set(x - 0.1, 0.225, z - 0.6);
      inner.add(lens);
    });
  }

  // 2: Titanium frame
  const frame = part(options.frameY ?? 3.1);
  {
    const fm = new THREE.MeshStandardMaterial({ color: 0x9aa0a8, metalness: 0.92, roughness: 0.38 });
    frame.add(slab(PW + 0.06, PL + 0.06, PR + 0.03, 0.4, fm, 0.04, rrPath(PW - 0.22, PL - 0.22, PR - 0.1)));
    const btn = (z, len) => {
      const b = new THREE.Mesh(new THREE.BoxGeometry(0.08, 0.12, len), fm);
      b.position.set(-PW / 2 - 0.07, 0.18, z);
      frame.add(b);
    };
    btn(-1.9, 0.45);
    btn(-1.25, 0.7);
    btn(-0.45, 0.7);
    const pb = new THREE.Mesh(new THREE.BoxGeometry(0.08, 0.12, 1.0), fm);
    pb.position.set(PW / 2 + 0.07, 0.18, -1.3);
    frame.add(pb);
  }

  // 3: Rich dark OLED Display
  const disp = part(options.dispY ?? 4.5);
  const scrT = makeTex(720, 1500, options.drawScreen || ((x, w, h) => {
    const g = x.createLinearGradient(0, 0, 0, h);
    g.addColorStop(0, "#050b16");
    g.addColorStop(0.55, "#0a2238");
    g.addColorStop(1, "#060e1a");
    x.fillStyle = g;
    x.fillRect(0, 0, w, h);
    const r = x.createRadialGradient(w * 0.5, h * 0.55, 20, w * 0.5, h * 0.55, w * 0.8);
    r.addColorStop(0, "rgba(0, 212, 255, 0.28)");
    r.addColorStop(1, "rgba(0, 212, 255, 0)");
    x.fillStyle = r;
    x.fillRect(0, 0, w, h);
    x.fillStyle = "#00d4ff";
    x.textAlign = "center";
    x.font = "700 34px Inter";
    x.fillText("SYSTEM DIAGNOSTICS", w / 2, 250);
    x.fillStyle = "#f4f2ee";
    x.font = "800 200px Inter";
    x.fillText("9:41", w / 2, 460);
    x.fillStyle = "#000";
    x.beginPath();
    x.roundRect(w / 2 - 110, 40, 220, 64, 32);
    x.fill();
  }));
  disp.add(
    slab(PW - 0.12, PL - 0.12, PR - 0.06, 0.05, new THREE.MeshStandardMaterial({ color: 0x050506, roughness: 0.35, metalness: 0.15 }), 0.01)
  );
  const dispMat = new THREE.MeshStandardMaterial({
    color: 0x101820,
    map: scrT,
    emissive: 0xffffff,
    emissiveMap: scrT,
    emissiveIntensity: 0.95,
    roughness: 0.65,
    metalness: 0.05,
  });
  const scr = slab(PW - 0.3, PL - 0.3, PR - 0.15, 0.01, dispMat, 0);
  faceUV(scr, PW - 0.3, PL - 0.3);
  scr.position.y = 0.055;
  disp.add(scr);

  // 4: Cover Glass (+ optional shatter cracks)
  const glass = part(options.glassY ?? 5.8);
  let crackMat = null;
  {
    const gm = new THREE.MeshPhysicalMaterial({
      color: 0xdcebf7,
      transparent: true,
      opacity: 0.12,
      roughness: 0.18,
      metalness: 0,
      clearcoat: 0.65,
      clearcoatRoughness: 0.12,
      depthWrite: false,
    });
    glass.add(slab(PW - 0.04, PL - 0.04, PR - 0.02, 0.05, gm, 0.03));
    const edge = new THREE.LineSegments(
      new THREE.EdgesGeometry(glass.children[0].geometry, 30),
      new THREE.LineBasicMaterial({ color: 0xcfd6de, transparent: true, opacity: 0.55 })
    );
    glass.add(edge);

    if (options.withCracks) {
      const crackT = makeTex(720, 1500, (ctx, w, h) => {
        ctx.clearRect(0, 0, w, h);
        const cx = w * 0.35;
        const cy = h * 0.42;
        ctx.strokeStyle = "rgba(255, 255, 255, 0.95)";
        ctx.lineCap = "round";
        for (let i = 0; i < 18; i++) {
          const ang = (i / 18) * Math.PI * 2 + (hash(i) - 0.5) * 0.25;
          ctx.lineWidth = i % 3 === 0 ? 5.0 : 2.4;
          ctx.beginPath();
          ctx.moveTo(cx, cy);
          let px = cx;
          let py = cy;
          for (let s = 1; s <= 6; s++) {
            const dist = (s / 6) * (260 + hash(i * 19 + s) * 440);
            const jitter = (hash(i * 31 + s) - 0.5) * 0.36;
            px = cx + Math.cos(ang + jitter) * dist;
            py = cy + Math.sin(ang + jitter) * dist;
            ctx.lineTo(px, py);
          }
          ctx.stroke();
        }
        [45, 110, 200].forEach((r, idx) => {
          ctx.lineWidth = 3.0 - idx * 0.6;
          ctx.strokeStyle = "rgba(255, 235, 220, 0.78)";
          ctx.beginPath();
          ctx.arc(cx, cy, r, 0, Math.PI * 2);
          ctx.stroke();
        });
      });
      crackMat = new THREE.MeshBasicMaterial({ map: crackT, transparent: true, opacity: 0, depthWrite: false });
      const crackPlane = new THREE.Mesh(new THREE.PlaneGeometry(PW - 0.22, PL - 0.22), crackMat);
      crackPlane.rotation.x = -Math.PI / 2;
      crackPlane.position.y = 0.085;
      glass.add(crackPlane);
    }
  }

  return { renderer, scene, camera, phone, parts, batMat, pcbMat, dispMat, crackMat };
}
