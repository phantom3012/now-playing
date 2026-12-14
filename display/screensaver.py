import os
import time
import random
import math
from collections import deque
import pygame
import display.display_utils as du
from datetime import datetime
import common.paths as paths


class ActiveAlbum:
    """State machine for a single animating album cover on the collage."""
    def __init__(self, image_dict, x, y, max_size, lifespan, screen_w, screen_h):
        self.base_image = image_dict['surface']
        self.image_path = image_dict['path'] 
        self.image_hash = image_dict.get('hash')
        self.x = float(x)
        self.y = float(y)
        self.max_size = max_size
        self.lifespan = lifespan
        
        self.screen_w = screen_w
        self.screen_h = screen_h
        self._clock_rect = pygame.Rect(self.screen_w - 470, self.screen_h - 270, 470, 270)
        self._wifi_rect = pygame.Rect(self.screen_w - 120, 0, 120, 100)
        
        self.age = 0.0
        self.state = 'INFLATING'  # INFLATING, HOLDING, DEFLATING, DEAD
        self.scale = 0.0
        self.fade_time = 1.5      # Time in seconds to grow/shrink
        
        # Determine randomized gentle translation speed and angle
        angle = random.uniform(0, 2 * math.pi)
        speed = random.uniform(8.0, 18.0) # Pixels per second (gentle drifting speed)
        self.vx = math.cos(angle) * speed
        self.vy = math.sin(angle) * speed
        
    def update(self, dt):
        """Updates internal scale, translates coordinates, and manages bounds during HOLDING."""
        self.age += dt
        
        if self.state == 'INFLATING':
            self.scale += dt / self.fade_time
            if self.scale >= 1.0:
                self.scale = 1.0
                self.state = 'HOLDING'
                
        elif self.state == 'HOLDING':
            # Translate position gently
            new_x = self.x + self.vx * dt
            new_y = self.y + self.vy * dt
            
            # Boundary guard: Keep within screensaver margins (15px padding)
            bounce_x = False
            bounce_y = False
            
            if new_x < 15 or new_x > self.screen_w - self.max_size - 15:
                bounce_x = True
            if new_y < 15 or new_y > self.screen_h - self.max_size - 15:
                bounce_y = True
                
            # Anti-Overlap Guards: Keep away from bottom-right clock and top-right Wi-Fi icon
            next_rect = pygame.Rect(new_x, new_y, self.max_size, self.max_size)
            if next_rect.colliderect(self._clock_rect) or next_rect.colliderect(self._wifi_rect):
                # Reverse both directions if heading into clock space
                bounce_x = True
                bounce_y = True
            
            # Apply translations or reverse vectors on bounce
            if bounce_x:
                self.vx = -self.vx
                self.x += self.vx * dt
            else:
                self.x = new_x
                
            if bounce_y:
                self.vy = -self.vy
                self.y += self.vy * dt
            else:
                self.y = new_y

            # Check if it's time to begin deflating (aging out)
            if self.age >= (self.lifespan - self.fade_time):
                self.state = 'DEFLATING'
                
        elif self.state == 'DEFLATING':
            self.scale -= dt / self.fade_time
            if self.scale <= 0.0:
                self.scale = 0.0
                self.state = 'DEAD'

    def draw(self, surface):
        """Calculates animations and renders the square."""
        if self.scale <= 0: 
            return
            
        # Smoothstep algorithm for organic easing (3x^2 - 2x^3)
        s = max(0.0, min(1.0, self.scale))
        smooth_s = s * s * (3 - 2 * s)
            
        current_size = int(self.max_size * smooth_s)
        if current_size <= 0: 
            return
            
        # Center the coordinate adjustments so it grows from the middle
        offset = (self.max_size - current_size) // 2
        draw_x = int(self.x) + offset
        draw_y = int(self.y) + offset
        
        try:
            if current_size == self.max_size:
                surface.blit(self.base_image, (draw_x, draw_y))
            else:
                scaled_img = pygame.transform.smoothscale(self.base_image, (current_size, current_size))
                scaled_img.set_alpha(int(255 * max(0.0, min(1.0, smooth_s))))
                surface.blit(scaled_img, (draw_x, draw_y))
        except Exception:
            pass


class ClockScreensaver:
    def __init__(self, width, height, scale_factor, font_regular, font_italic):
        self.width = width
        self.height = height
        self.scale_factor = scale_factor
        self.cache_dir = paths.ALBUM_CACHE_DIR
        os.makedirs(self.cache_dir, exist_ok=True)
        
        # Font safely setup
        try:
            self.clock_font = pygame.font.Font(font_regular, int(80 * scale_factor))
            self.date_font = pygame.font.Font(font_regular, int(30 * scale_factor))
        except Exception:
            self.clock_font = pygame.font.SysFont('sans-serif', int(80 * scale_factor))
            self.date_font = pygame.font.SysFont('sans-serif', int(30 * scale_factor))
            
        self.active_albums = []
        self.cached_images = []
        self._cached_by_path = {}
        self.recent_hashes = deque(maxlen=12)
        self.theme_primary = (210, 210, 215)
        self.theme_secondary = (175, 175, 185)
        self._clock_cache_key = None
        self._clock_cache = None
        
        # Grid parameters
        self.album_size = int(self.height * 0.25) 
        self.last_spawn_time = 0
        self.spawn_interval = 2.0 
        
        self.last_update_time = time.time()
        self.wifi_connected = False
        self.wifi_bars = 0
        self.last_wifi_poll = 0.0
        self.wifi_poll_interval = 5.0
        self._wifi_icon_cache = {}
        self.refresh_cache()
    
    def set_theme_colors(self, primary, secondary):
        """Updates the subtle clock gradient colors from the last played track."""
        def _lift(rgb):
            return tuple(int(c * 0.45 + 225 * 0.55) for c in rgb[:3])
        self.theme_primary = _lift(primary)
        self.theme_secondary = _lift(secondary)
        self._clock_cache_key = None

    def _draw_from_bag(self, active_hashes):
        """Draws the next album from a shuffled bag, avoiding on-screen and recently shown covers."""
        if not self.cached_images:
            return None

        if not getattr(self, 'shuffle_bag', None):
            self.shuffle_bag = list(self.cached_images)
            random.shuffle(self.shuffle_bag)

        avoid = active_hashes | set(self.recent_hashes)
        for _ in range(len(self.shuffle_bag)):
            candidate = self.shuffle_bag.pop()
            h = candidate.get('hash')
            if h not in avoid:
                if h is not None:
                    self.recent_hashes.append(h)
                return candidate
            self.shuffle_bag.insert(0, candidate)

        for _ in range(len(self.shuffle_bag)):
            candidate = self.shuffle_bag.pop()
            h = candidate.get('hash')
            if h not in active_hashes:
                if h is not None:
                    self.recent_hashes.append(h)
                return candidate
            self.shuffle_bag.insert(0, candidate)

        available = [img for img in self.cached_images if img.get('hash') not in active_hashes]
        return random.choice(available) if available else None
    
    def refresh_cache(self):
        """Incrementally syncs the history directory into the in-memory surface pool."""
        if not os.path.exists(self.cache_dir):
            self._cached_by_path.clear()
            self.cached_images = []
            self.shuffle_bag = []
            return

        current_files = {
            os.path.join(self.cache_dir, f)
            for f in os.listdir(self.cache_dir)
            if f.endswith('.png')
        }

        changed = False
        for old_path in list(self._cached_by_path.keys()):
            if old_path not in current_files:
                del self._cached_by_path[old_path]
                changed = True

        for f in sorted(current_files):
            if f in self._cached_by_path:
                continue
            try:
                img = pygame.image.load(f).convert_alpha()
                img = pygame.transform.smoothscale(img, (self.album_size, self.album_size))
                img_hash = du.get_surface_signature(img)
                self._cached_by_path[f] = {'path': f, 'surface': img, 'hash': img_hash}
                changed = True
            except Exception:
                pass

        if changed or not self.cached_images:
            self.cached_images = list(self._cached_by_path.values())
            self.shuffle_bag = []

    def _get_valid_position(self, size):
        """Rejection sampling to find an overlapping-free coordinate on the screen."""
        # Bounding boxes for bottom-right clock and top-right Wi-Fi icon
        clock_rect = pygame.Rect(self.width - 470, self.height - 270, 470, 270)
        wifi_rect = pygame.Rect(self.width - 120, 0, 120, 100)
        
        for _ in range(50):  # Give up after 50 random attempts to save CPU
            x = random.randint(20, self.width - size - 20)
            y = random.randint(20, self.height - size - 20)
            test_rect = pygame.Rect(x, y, size, size)
            
            # Avoid Clock and Wi-Fi icon
            if test_rect.colliderect(clock_rect) or test_rect.colliderect(wifi_rect):
                continue
                
            # Avoid other active covers
            overlap = False
            for active in self.active_albums:
                active_rect = pygame.Rect(int(active.x), int(active.y), size, size)
                # Enforce a small padding gap on spawn
                if test_rect.colliderect(active_rect.inflate(30, 30)):
                    overlap = True
                    break
                    
            if not overlap:
                return x, y
                
        return None

    def _try_spawn(self):
        """Attempts to add a new image to the collage."""
        if len(self.active_albums) >= 8: 
            return
            
        active_hashes = {album.image_hash for album in self.active_albums if album.image_hash is not None}
        available_images = [img for img in self.cached_images if img.get('hash') not in active_hashes]
        
        if not available_images:
            return
            
        pos = self._get_valid_position(self.album_size)
        if pos:
            x, y = pos
            img_dict = self._draw_from_bag(active_hashes)
            if img_dict is None:
                return
            lifespan = random.uniform(11.0, 16.0) 
            self.active_albums.append(ActiveAlbum(img_dict, x, y, self.album_size, lifespan, self.width, self.height))

    @staticmethod
    def _read_wifi_status():
        """Reads wlan0 link state and signal strength (dBm) from sysfs/procfs."""
        try:
            with open('/sys/class/net/wlan0/operstate', 'r', encoding='utf-8') as f:
                if f.read().strip() != 'up':
                    return False, 0
        except OSError:
            return False, 0

        try:
            with open('/proc/net/wireless', 'r', encoding='utf-8') as f:
                for line in f:
                    if 'wlan0:' in line:
                        parts = line.split()
                        # Format: wlan0: status link level noise ...
                        level_dbm = float(parts[3].rstrip('.'))
                        if level_dbm >= -65:
                            return True, 4
                        elif level_dbm >= -75:
                            return True, 3
                        elif level_dbm >= -85:
                            return True, 2
                        else:
                            return True, 1
        except (OSError, ValueError, IndexError):
            pass

        return False, 0

    def _get_wifi_icon_surface(self, connected, bars):
        """Returns a cached, supersampled phone-style Wi-Fi icon surface."""
        key = (connected, bars)
        if key in self._wifi_icon_cache:
            return self._wifi_icon_cache[key]

        target_w = max(36, int(56 * self.scale_factor))
        target_h = max(28, int(44 * self.scale_factor))
        ss = 4  # 4x supersampling for crisp anti-aliased arcs
        w, h = target_w * ss, target_h * ss

        hi_res = pygame.Surface((w, h), pygame.SRCALPHA)
        cx = w // 2
        cy = int(h * 0.84)

        active_color = (210, 210, 215)
        dim_color = (65, 65, 72)
        off_color = (75, 75, 82)
        slash_color = (215, 85, 85)

        dot_radius = max(4, int(4.5 * ss * self.scale_factor))
        arc_thickness = max(4, int(4.0 * ss * self.scale_factor))
        radii = [
            int(12.5 * ss * self.scale_factor),
            int(21.0 * ss * self.scale_factor),
            int(29.5 * ss * self.scale_factor),
        ]

        # Base dot (level >= 1)
        dot_col = (active_color if bars >= 1 else dim_color) if connected else off_color
        pygame.draw.circle(hi_res, dot_col, (cx, cy), dot_radius)

        # Three concentric Wi-Fi arcs (45 deg to 135 deg)
        start_angle = math.radians(45)
        end_angle = math.radians(135)
        for idx, r in enumerate(radii, start=2):
            col = (active_color if bars >= idx else dim_color) if connected else off_color
            rect = pygame.Rect(cx - r, cy - r, r * 2, r * 2)
            pygame.draw.arc(hi_res, col, rect, start_angle, end_angle, arc_thickness)

        # Disconnected diagonal slash
        if not connected:
            pad_x = int(w * 0.18)
            pad_y = int(h * 0.14)
            pygame.draw.line(
                hi_res, slash_color,
                (pad_x, pad_y), (w - pad_x, h - pad_y),
                max(4, int(4.2 * ss * self.scale_factor))
            )

        icon = pygame.transform.smoothscale(hi_res, (target_w, target_h))
        self._wifi_icon_cache[key] = icon
        return icon

    def _draw_wifi_icon(self, surface, now):
        """Polls Wi-Fi status periodically and renders the top-right status icon."""
        if now - self.last_wifi_poll >= self.wifi_poll_interval:
            self.last_wifi_poll = now
            self.wifi_connected, self.wifi_bars = self._read_wifi_status()

        icon = self._get_wifi_icon_surface(self.wifi_connected, self.wifi_bars)
        margin_x = int(32 * self.scale_factor)
        margin_y = int(26 * self.scale_factor)
        rect = icon.get_rect(topright=(self.width - margin_x, margin_y))
        surface.blit(icon, rect)

    def _apply_vertical_gradient(self, text_surf, top_color, bottom_color):
        """Applies a subtle vertical gradient to a white-rendered text surface."""
        w, h = text_surf.get_size()
        if w <= 0 or h <= 0:
            return text_surf
        grad = pygame.Surface((1, h), pygame.SRCALPHA)
        for y in range(h):
            t = y / max(1, h - 1)
            r = int(top_color[0] + (bottom_color[0] - top_color[0]) * t)
            g = int(top_color[1] + (bottom_color[1] - top_color[1]) * t)
            b = int(top_color[2] + (bottom_color[2] - top_color[2]) * t)
            grad.set_at((0, y), (r, g, b, 255))
        grad = pygame.transform.scale(grad, (w, h))
        out = text_surf.copy()
        out.blit(grad, (0, 0), special_flags=pygame.BLEND_RGBA_MULT)
        return out

    def _draw_clock(self, surface, now):
        """Renders the cached gradient date/time with a slow anti-burn-in jiggle."""
        jiggle_x = math.sin(now * 0.4) * 10
        jiggle_y = math.cos(now * 0.25) * 6

        base_x = self.width - 40
        base_y = self.height - 40

        now_dt = datetime.now()
        time_str = now_dt.strftime("%H:%M")
        date_str = now_dt.strftime("%A, %b %d")
        cache_key = (time_str, date_str, self.theme_primary, self.theme_secondary)

        if self._clock_cache_key != cache_key or self._clock_cache is None:
            raw_time = self.clock_font.render(time_str, True, (255, 255, 255))
            time_surf = self._apply_vertical_gradient(raw_time, self.theme_primary, self.theme_secondary)
            date_color = tuple(int(c * 0.78) for c in self.theme_secondary)
            date_surf = self.date_font.render(date_str, True, date_color)

            time_shadow = self.clock_font.render(time_str, True, (0, 0, 0))
            time_shadow.set_alpha(120)
            date_shadow = self.date_font.render(date_str, True, (0, 0, 0))
            date_shadow.set_alpha(120)

            self._clock_cache = (time_surf, date_surf, time_shadow, date_shadow)
            self._clock_cache_key = cache_key
        else:
            time_surf, date_surf, time_shadow, date_shadow = self._clock_cache

        time_rect = time_surf.get_rect(bottomright=(base_x + jiggle_x, base_y - 45 + jiggle_y))
        date_rect = date_surf.get_rect(topright=(base_x + jiggle_x, time_rect.bottom + 5))

        surface.blit(time_shadow, time_rect.move(3, 3))
        surface.blit(date_shadow, date_rect.move(2, 2))
        surface.blit(time_surf, time_rect)
        surface.blit(date_surf, date_rect)

    def render(self, surface):
        """Main tick function called by the display engine."""
        now = time.time()
        dt = now - self.last_update_time
        self.last_update_time = now
        
        # Clean, dark background
        surface.fill((12, 12, 15)) 
        
        # Update and prune albums
        for album in self.active_albums[:]:
            album.update(dt)
            if album.state == 'DEAD':
                self.active_albums.remove(album)
                
        # Spawning mechanism to keep background active
        if self.cached_images:
            while len(self.active_albums) < 5:
                active_hashes = {album.image_hash for album in self.active_albums if album.image_hash is not None}
                available_images = [img for img in self.cached_images if img.get('hash') not in active_hashes]
                
                if not available_images:
                    break
                    
                pos = self._get_valid_position(self.album_size)
                if not pos:
                    break
                    
                x, y = pos
                img_dict = self._draw_from_bag(active_hashes)
                if img_dict is None:
                    break
                lifespan = random.uniform(6.0, 16.0)
                self.active_albums.append(ActiveAlbum(img_dict, x, y, self.album_size, lifespan, self.width, self.height))

            if len(self.active_albums) < 8 and (now - self.last_spawn_time > self.spawn_interval):
                self.spawn_interval = random.uniform(1.0, 3.5)
                self.last_spawn_time = now
                self._try_spawn()

        # Render active floating albums
        for album in self.active_albums:
            album.draw(surface)
                
        self._draw_clock(surface, now)
        self._draw_wifi_icon(surface, now)
